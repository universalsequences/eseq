"""Extract Crucible's 2D 8-Solid Material Manifold + 24-Channel Real Overtone-Evolution & Gesture Dataset.

Strictly real acoustic VSCO-2-CE studio recordings (zero synthetic data!):
  - Copies Bronze's verified 0.33 Hz 128-mode + 16-band physical body tables into
    content/instruments/Synths/Crucible/data/ so Bronze stays 100% untouched.
  - Builds a clean 2-D acoustic PCA manifold of the 8 real solids (`solid_map.json` +
    `solid_xy.json`) from their fitted 128-mode eigenfrequency, decay, and spectral tables.
  - Extracts 24-channel @hop 512 (86.13 Hz) closed-loop trajectories from BOTH:
      * Single-strike studio recordings of all 8 solids (regime 0: "Strike Bloom", paired
        with each solid's true 2D (solid_x, solid_y) coordinate — disjoint from ref_a test files!)
      * 45 real continuous metallic gesture recordings (regimes 1..7)
  - Target channels y_t [24] in [0, 1]:
      y[0..15] : 16 log-spaced spectral bands (70 Hz..15.5 kHz) relative overtone evolution
                 centered at 0.5 (surviving/blooming partials -> 0.85..0.95, damped -> 0.05..0.15)
      y[16..21]: 6 physical exciter controls [rate, vel, bow, pos, wash, brt]
      y[22]    : inharm_flux (instantaneous spectral flux / dispersion shock)
      y[23]    : plate_bloom (upper-to-low nonlinear energy transfer / shimmer bloom)
  - Closed-loop audio feedback fb_t [3] in [0, 1]:
      [plate_rms, plate_bright, low_rms]
"""

import json
import math
import os
import shutil
import warnings

import numpy as np
from scipy.io import wavfile
from scipy.signal import resample_poly

warnings.filterwarnings("ignore", category=wavfile.WavFileWarning)

SR = 44100
HOP = 512
N_FFT = 2048
N_BANDS = 16
VSCO = ".local/datasets/tecton/raw/vsco/VSCO-2-CE-1.1.0"
BRONZE_DATA = "content/instruments/Synths/Bronze/data"
CRUCIBLE_DATA = "content/instruments/Synths/Crucible/data"
OUT_DIR = ".local/datasets/crucible_overtone"

# Single-strike studio recordings per solid (strictly disjoint from benchmark_perceptual.py ref_a!)
# Tuple: (solid_id, [relative paths in VSCO])
SOLID_STRIKE_CLIPS = [
    (0, [
        "Miscellania Raw/Misc 2/NepaleseBells/fx2_short_r02_main.wav",
        "Miscellania Raw/Misc 2/NepaleseBells/fx2_short_r04_main.wav",
        "Miscellania Raw/Misc 2/NepaleseBells/fx2_short_r01_main.wav",
    ]),
    (1, [
        "VSCO 1 Percussion/varMetal/Gong/gong_hit_ff.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_hit_mf.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_hit_p.wav",
    ]),
    (2, [
        "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_fff_loose.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_ff_tight.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_mp_loose.wav",
    ]),
    (3, [
        "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_desc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_slowAsc1.wav",
    ]),
    (4, [
        "Percussion/Glock/glock_medium_G5.wav",
        "Percussion/Glock/glock_medium_G4.wav",
        "Percussion/Glock/glock_medium_C6.wav",
    ]),
    (5, [
        "Percussion/Marimba/Marimba_hit_Outrigger_F3_loud_01.wav",
        "Percussion/Marimba/Marimba_hit_Outrigger_G4_loud_01.wav",
        "Percussion/Marimba/Marimba_hit_Outrigger_C5_loud_01.wav",
    ]),
    (6, [
        "VSCO 1 Percussion/varMetal/triangle/1/triangle1_hit_mp.wav",
        "VSCO 1 Percussion/varMetal/triangle/2/triangle2_hit_mf.wav",
        "VSCO 1 Percussion/varMetal/triangle/3/triangle3_hit_f.wav",
    ]),
    (7, [
        "Percussion/BrakeDrum1_Hammer_v3_Sum.wav",
        "Percussion/BrakeDrum1_Hammer_v1_Sum.wav",
        "Percussion/Anvil1_Hammer_v2_Sum.wav",
    ]),
]

# Regimes 1..7: Continuous metallic gestures (each paired with its natural home solid_id)
# Tuple: (regime_id, slug, label, home_solid_id, [paths])
GESTURE_REGIMES = [
    (1, "gong_roll", "Gong Roll", 1, [
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_long_f.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_long_ff.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_medium_f.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_medium_ff.wav",
    ]),
    (2, "bowed_halo", "Bowed Halo", 2, [
        "Percussion/susCymb1-bow-1.wav",
        "Percussion/susCymb1-bow-2.wav",
        "Percussion/susCymb1-bow-3.wav",
        "Percussion/susCymb1-bow-4.wav",
        "Percussion/gongscrape_pp.wav",
    ]),
    (3, "cymbal_swell", "Cymbal Swell", 2, [
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll1.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll2_cresc.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll3_ff.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll4_fff_long.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll5_long_p.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_woodmall_roll_cresc.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_woodmall_roll_fx.wav",
    ]),
    (4, "edge_scrape", "Edge Scrape", 1, [
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_1.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_2.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_3.wav",
        "Percussion/gongscrape_mf.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_1.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_2.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_3.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_continuous.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_rapid.wav",
        "Percussion/susCymb1-scrape1_v1.wav",
        "Percussion/susCymb1-scrape2_v1.wav",
    ]),
    (5, "chime_drift", "Chime Drift", 3, [
        "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_desc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_fastAsc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_random.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_slowAsc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_slowDesc1.wav",
    ]),
    (6, "bell_cascade", "Bell Cascade", 0, [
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
    (7, "triangle_trill", "Triangle Trill", 6, [
        "VSCO 1 Percussion/varMetal/triangle/1/triangle1_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/2/triangle2_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/3/triangle3_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/4/triangle4_roll1.wav",
        "Percussion/Triangle3-Roll_v2_rr1_Sum.wav",
        "Percussion/Triangle6-Roll_v2_rr1_Sum.wav",
    ]),
]

REGIME_META = [
    {"id": 0, "slug": "strike_bloom", "label": "Strike Bloom"},
    {"id": 1, "slug": "gong_roll", "label": "Gong Roll"},
    {"id": 2, "slug": "bowed_halo", "label": "Bowed Halo"},
    {"id": 3, "slug": "cymbal_swell", "label": "Cymbal Swell"},
    {"id": 4, "slug": "edge_scrape", "label": "Edge Scrape"},
    {"id": 5, "slug": "chime_drift", "label": "Chime Drift"},
    {"id": 6, "slug": "bell_cascade", "label": "Bell Cascade"},
    {"id": 7, "slug": "triangle_trill", "label": "Triangle Trill"},
]


def load_44k(path):
    sr, d = wavfile.read(path)
    if d.dtype == np.int16:
        x = d.astype(np.float64) / 32768.0
    elif d.dtype == np.int32:
        x = d.astype(np.float64) / 2147483648.0
    else:
        x = d.astype(np.float64)
    if x.ndim > 1:
        x = x.mean(axis=1)
    if sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g)
    return x.astype(np.float64)


def copy_bronze_body_data():
    os.makedirs(CRUCIBLE_DATA, exist_ok=True)
    for fn in os.listdir(BRONZE_DATA):
        if fn.endswith(".json") and fn != "gesture_map.json":
            shutil.copy2(os.path.join(BRONZE_DATA, fn), os.path.join(CRUCIBLE_DATA, fn))


def build_solid_manifold():
    """Compute a clean 2D acoustic PCA manifold for the 8 real VSCO solids from their 128-mode tables."""
    meta = json.load(open(os.path.join(CRUCIBLE_DATA, "body_meta.json")))
    bodies = meta["bodies"]
    n_b = len(bodies)
    log_r = np.array(json.load(open(os.path.join(CRUCIBLE_DATA, "body_log_ratios.json"))), dtype=np.float64).reshape(n_b, -1)
    log_l = np.array(json.load(open(os.path.join(CRUCIBLE_DATA, "body_log_losses.json"))), dtype=np.float64).reshape(n_b, -1)
    gains = np.abs(np.array(json.load(open(os.path.join(CRUCIBLE_DATA, "body_gains.json"))), dtype=np.float64)).reshape(n_b, -1)

    feats = []
    decay_curves = []
    for i, b in enumerate(bodies):
        w = gains[i] / (gains[i].sum() + 1e-12)
        f_hz = b["anchor_hz"] * np.exp(log_r[i])
        log_f = np.log2(np.clip(f_hz, 30.0, 20000.0))
        sig = np.exp(log_l[i])

        cent = float(np.sum(w * log_f))
        spread = float(np.sqrt(np.sum(w * (log_f - cent) ** 2)))
        mean_log_sig = float(np.sum(w * np.log(sig + 1e-4)))
        hi_ratio = float(np.sum(w[f_hz > 2800.0]))
        lo_ratio = float(np.sum(w[f_hz < 500.0]))
        # Spectral entropy (dense plate vs sparse pure bar)
        p = w / (w.sum() + 1e-12)
        ent = float(-np.sum(p * np.log(p + 1e-12)))
        feats.append([cent, spread, mean_log_sig, hi_ratio, lo_ratio, ent])

        # 64-step representative physical energy decay envelope over 2.5 seconds
        t = np.linspace(0.0, 2.5, 64)
        e_curve = np.sum(w[:, None] * np.exp(-sig[:, None] * t[None, :]), axis=0)
        e_curve = e_curve / (e_curve[0] + 1e-9)
        decay_curves.append([round(float(v), 4) for v in e_curve])

    F = np.array(feats, dtype=np.float64)
    F = (F - F.mean(axis=0)) / (F.std(axis=0) + 1e-9)
    _, _, vt = np.linalg.svd(F, full_matrices=False)
    xy = F @ vt[:2].T
    # Normalize cleanly to [-0.82, +0.82]
    for d in range(2):
        mx = float(np.max(np.abs(xy[:, d])) + 1e-9)
        xy[:, d] = 0.82 * xy[:, d] / mx

    # Gentle repulsion pass if any two solids are closer than 0.34 so all 8 landmarks are crisp on the map!
    for _ in range(40):
        for i in range(n_b):
            for j in range(i + 1, n_b):
                diff = xy[i] - xy[j]
                dist = float(np.linalg.norm(diff) + 1e-9)
                if dist < 0.36:
                    push = 0.5 * (0.36 - dist) * (diff / dist)
                    xy[i] += push
                    xy[j] -= push
        xy = np.clip(xy, -0.88, 0.88)

    # Size dim reflects sustained resonance (inverse mean damping)
    sz_raw = -F[:, 2]
    sz_raw = 1.2 * sz_raw / (np.max(np.abs(sz_raw)) + 1e-9)

    solid_xy = []
    scores = []
    names = []
    for i, b in enumerate(bodies):
        names.append(b["short_name"])
        x_val = round(float(xy[i, 0]), 4)
        y_val = round(float(xy[i, 1]), 4)
        s_val = round(float(sz_raw[i]), 4)
        solid_xy.append({"id": i, "slug": b["slug"], "name": b["short_name"], "xy": [x_val, y_val], "size": s_val})
        scores.append([round(x_val * 1.65, 4), round(y_val * 1.65, 4), s_val])

    solid_map = {
        "version": 1,
        "voice": "crucible",
        "axes": ["plate · bar", "warm · bright", "ring"],
        "names": names,
        "scores": scores,
        "codes": scores,
        "dims": {"x": 1, "y": 2, "size": 3},
        "lattice": {"members": decay_curves, "pairs": {}},
    }
    with open(os.path.join(CRUCIBLE_DATA, "solid_map.json"), "w") as f:
        json.dump(solid_map, f, separators=(",", ":"))
    with open(os.path.join(CRUCIBLE_DATA, "solid_xy.json"), "w") as f:
        json.dump({"solids": solid_xy, "plot_scale": 1.65}, f, indent=2)
    print("2D 8-Solid Material Manifold:")
    for s in solid_xy:
        print(f"  [{s['id']}] {s['name']:16s} xy=({s['xy'][0]:+.3f}, {s['xy'][1]:+.3f}) ring={s['size']:+.2f}")
    return np.array([s["xy"] for s in solid_xy], dtype=np.float32)


def smooth_1p(x, alpha):
    y = np.empty_like(x)
    s = x[0]
    for i in range(len(x)):
        s = s + alpha * (x[i] - s)
        y[i] = s
    return y


def extract_clip_24(x, is_strike=False):
    """Extract [T, 24] target controls + [T, 3] closed-loop feedback at hop=512."""
    x = x - np.mean(x)
    pk = float(np.max(np.abs(x)) + 1e-12)
    x = x / pk
    # Trim silent / ppp pre-roll lead-in cleanly (-28 dB for strikes, -26 dB for gestures)
    th = 10.0 ** ((-28.0 if is_strike else -26.0) / 20.0)
    hits = np.where(np.abs(x) >= th)[0]
    if len(hits) == 0:
        return None, None
    s0 = max(0, int(hits[0]) - (int(0.004 * SR) if is_strike else int(0.02 * SR)))
    max_sec = 4.5 if is_strike else 10.0
    x = x[s0:min(len(x), s0 + int(max_sec * SR))]
    # Trim trailing dead silence (< -52 dB)
    tail_hits = np.where(np.abs(x) >= 10.0 ** (-52.0 / 20.0))[0]
    if len(tail_hits) > 0:
        x = x[:min(len(x), int(tail_hits[-1]) + int(0.15 * SR))]
    if len(x) < N_FFT + 20 * HOP:
        return None, None

    win = np.hanning(N_FFT)
    n_frames = (len(x) - N_FFT) // HOP + 1
    freqs = np.fft.rfftfreq(N_FFT, 1.0 / SR)
    edges = np.geomspace(70.0, 15500.0, N_BANDS + 1)

    band_masks = []
    for b in range(N_BANDS):
        m = (freqs >= edges[b]) & (freqs < edges[b + 1])
        if not np.any(m):
            idx = int(np.argmin(np.abs(freqs - math.sqrt(edges[b] * edges[b + 1]))))
            m[idx] = True
        band_masks.append(m)

    low_m = (freqs >= 40.0) & (freqs < 550.0)
    hi_m = (freqs >= 2200.0) & (freqs < 16000.0)
    shimmer_m = (freqs >= 1600.0) & (freqs < 14000.0)
    brt_m = (freqs >= 3400.0) & (freqs < 16000.0)
    cent_m = (freqs >= 80.0) & (freqs < 15000.0)
    log_f_cent = np.log2(freqs[cent_m] / 80.0) / math.log2(15000.0 / 80.0)

    mag_prev = None
    spec16 = np.zeros((n_frames, N_BANDS), dtype=np.float64)
    rms_arr = np.zeros(n_frames, dtype=np.float64)
    low_arr = np.zeros(n_frames, dtype=np.float64)
    hi_arr = np.zeros(n_frames, dtype=np.float64)
    brt_arr = np.zeros(n_frames, dtype=np.float64)
    flux_arr = np.zeros(n_frames, dtype=np.float64)
    cent_arr = np.zeros(n_frames, dtype=np.float64)
    flat_arr = np.zeros(n_frames, dtype=np.float64)
    bloom_arr = np.zeros(n_frames, dtype=np.float64)

    for t in range(n_frames):
        seg = x[t * HOP: t * HOP + N_FFT]
        rms = math.sqrt(float(np.mean(seg * seg)) + 1e-12)
        rms_arr[t] = rms
        spec = np.abs(np.fft.rfft(seg * win)) / (N_FFT * 0.25)
        pwr = spec * spec + 1e-12
        log_m = np.log1p(12.0 * spec)

        # 16 log-spaced spectral bands in dB relative to frame mean -> stays sharp throughout decay!
        b_db = np.array([10.0 * math.log10(float(np.mean(pwr[m])) + 1e-12) for m in band_masks])
        b_rel = b_db - float(np.mean(b_db))
        # Sigmoid map around 0 dB with 10 dB scale -> [0, 1], 0.5 = neutral
        spec16[t] = 1.0 / (1.0 + np.exp(-np.clip(b_rel / 10.0, -6.0, 6.0)))

        tot_p = float(np.sum(pwr)) + 1e-12
        low_arr[t] = math.sqrt(float(np.sum(pwr[low_m])) / (float(np.sum(low_m)) + 1.0))
        hi_arr[t] = math.sqrt(float(np.sum(pwr[hi_m])) / tot_p)
        brt_arr[t] = float(np.sum(pwr[brt_m]) / tot_p)
        bloom_arr[t] = float(np.sum(pwr[shimmer_m]) / (float(np.sum(pwr[low_m])) + float(np.sum(pwr[shimmer_m])) + 1e-12))

        p_c = pwr[cent_m]
        cent_arr[t] = float(np.sum(p_c * log_f_cent) / (np.sum(p_c) + 1e-12))
        geo = math.exp(float(np.mean(np.log(pwr[cent_m]))))
        ari = float(np.mean(pwr[cent_m]))
        flat_arr[t] = geo / (ari + 1e-12)

        if mag_prev is not None:
            diff = np.maximum(0.0, log_m - mag_prev)
            flux_arr[t] = float(np.mean(diff))
        mag_prev = log_m

    # Smooth 16-band overtone trajectories slightly (2-hop = ~23 ms) so they are learnable & zipper-free
    for b in range(N_BANDS):
        spec16[:, b] = smooth_1p(spec16[:, b], 0.42)

    rms_norm = np.clip(rms_arr / (np.percentile(rms_arr, 95) + 1e-6), 0.0, 1.0)
    flux_norm = np.clip(flux_arr / (np.percentile(flux_arr, 95) + 1e-6), 0.0, 1.0)
    flux_sm = smooth_1p(flux_norm, 0.25)

    # 6 physical exciter channels matching Bronze's proven physical ranges
    if is_strike:
        # Single-strike takes: zero continuous roll/bow after initial attack!
        rate = np.zeros(n_frames, dtype=np.float64)
        vel = smooth_1p(rms_norm, 0.35)
        bow = np.zeros(n_frames, dtype=np.float64)
    else:
        rate = np.clip(smooth_1p(flux_norm * 1.15, 0.16), 0.0, 1.0)
        vel = np.clip(smooth_1p(rms_norm, 0.22), 0.0, 1.0)
        # Continuous bow/scrape is high when sustained RMS is high while onset flux is low-to-moderate
        bow_raw = np.clip(rms_norm * (1.0 - 0.85 * flux_sm) * (1.0 - 0.5 * flat_arr), 0.0, 1.0)
        bow = np.clip(smooth_1p(bow_raw, 0.12), 0.0, 1.0)

    pos = np.clip(smooth_1p(cent_arr, 0.25), 0.0, 1.0)
    wash = np.clip(smooth_1p(rms_norm * (0.35 + 0.65 * np.sqrt(np.clip(flat_arr, 0.0, 1.0))), 0.18), 0.0, 1.0)
    brt = np.clip(smooth_1p(np.sqrt(np.clip(brt_arr * 2.2, 0.0, 1.0)), 0.25), 0.0, 1.0)
    inharm_flux = np.clip(smooth_1p(np.sqrt(flux_norm), 0.30), 0.0, 1.0)
    plate_bloom = np.clip(smooth_1p(bloom_arr, 0.22), 0.0, 1.0)

    y24 = np.concatenate([
        spec16,
        np.stack([rate, vel, bow, pos, wash, brt, inharm_flux, plate_bloom], axis=-1),
    ], axis=-1).astype(np.float32)

    fb3 = np.stack([
        np.clip(smooth_1p(rms_arr * 3.2, 0.25), 0.0, 1.0),
        np.clip(smooth_1p(hi_arr, 0.25), 0.0, 1.0),
        np.clip(smooth_1p(low_arr * 8.0, 0.25), 0.0, 1.0),
    ], axis=-1).astype(np.float32)

    return y24, fb3


def main():
    copy_bronze_body_data()
    solid_xy = build_solid_manifold()

    os.makedirs(OUT_DIR, exist_ok=True)
    clips_meta = []
    npz_data = {}
    rids = []
    sids = []
    sxys = []
    idx = 0
    total_steps = 0

    # 1. Regime 0: Single-strike studio recordings of all 8 solids
    for sid, rels in SOLID_STRIKE_CLIPS:
        for rel in rels:
            full = os.path.join(VSCO, rel)
            if not os.path.exists(full):
                continue
            y24, fb3 = extract_clip_24(load_44k(full), is_strike=True)
            if y24 is None:
                continue
            npz_data[f"ctrl_{idx}"] = y24
            npz_data[f"fb_{idx}"] = fb3
            rids.append(0)
            sids.append(sid)
            sxys.append(solid_xy[sid].tolist())
            clips_meta.append({"idx": idx, "rid": 0, "sid": sid, "file": rel, "steps": int(len(y24))})
            total_steps += len(y24)
            idx += 1

    # 2. Regimes 1..7: Continuous metallic gestures
    for rid, slug, label, home_sid, rels in GESTURE_REGIMES:
        for rel in rels:
            full = os.path.join(VSCO, rel)
            if not os.path.exists(full):
                continue
            y24, fb3 = extract_clip_24(load_44k(full), is_strike=False)
            if y24 is None:
                continue
            npz_data[f"ctrl_{idx}"] = y24
            npz_data[f"fb_{idx}"] = fb3
            rids.append(rid)
            sids.append(home_sid)
            sxys.append(solid_xy[home_sid].tolist())
            clips_meta.append({"idx": idx, "rid": rid, "sid": home_sid, "file": rel, "steps": int(len(y24))})
            total_steps += len(y24)
            idx += 1

    npz_data["n_clips"] = np.array(idx, dtype=np.int32)
    npz_data["rids"] = np.array(rids, dtype=np.int32)
    npz_data["sids"] = np.array(sids, dtype=np.int32)
    npz_data["sxys"] = np.array(sxys, dtype=np.float32)
    npz_data["solid_xy"] = solid_xy

    np.savez(os.path.join(OUT_DIR, "overtone_dataset.npz"), **npz_data)
    meta = {
        "sr": SR, "hop": HOP, "n_regimes": 8, "n_bands": N_BANDS, "out_dim": 24, "fb_dim": 3,
        "n_clips": idx, "total_steps": total_steps,
        "regimes": REGIME_META,
        "clips": clips_meta,
    }
    with open(os.path.join(OUT_DIR, "meta.json"), "w") as f:
        json.dump(meta, f, indent=2)

    # Print summary per regime
    print(f"\nExtracted {idx} real VSCO-2-CE clips ({total_steps} @hop 512 frames, 24 target channels):")
    for r in REGIME_META:
        rid = r["id"]
        sub = [npz_data[f"ctrl_{c['idx']}"] for c in clips_meta if c["rid"] == rid]
        if not sub:
            continue
        cat = np.concatenate(sub, axis=0)
        spec_std = float(np.mean(np.std(cat[:, :16], axis=0)))
        mu_g = cat[:, 16:].mean(axis=0)
        print(f"  [{rid}] {r['label']:15s} (n={len(sub):2d}, T={len(cat):5d}) | spec16_std={spec_std:.3f} | "
              f"rate={mu_g[0]:.2f} vel={mu_g[1]:.2f} bow={mu_g[2]:.2f} flux={mu_g[6]:.2f} bloom={mu_g[7]:.2f}")


if __name__ == "__main__":
    main()
