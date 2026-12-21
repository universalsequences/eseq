"""High-resolution (0.67 Hz) octave-stratified, Parseval-calibrated 96-mode + 8-band contact solid extractor.

Physical features extracted directly from studio VSCO-2-CE training takes (holding out benchmark ref_a):
  1. 96-mode octave-stratified frequencies preserving real doublets (0.67 Hz FFT resolution).
  2. True 3-window decay fitting (0..70ms -> 70..320ms -> 320..1200ms) so fast clangs (Anvil,
     Marimba wood knock, Crash Cymbal low modes) get exact fast decay rates while bells/gongs ring.
  3. Bipolar spatial mode-shape signs (+1/-1) eliminating artificial coherent t=0 phase zap and
     producing authentic opposite-phase antisymmetric doublet beating on Bronze Bell & Steel Triangle!
  4. Exact closed-form Parseval Bark-band energy calibration across all 24 Bark bands.
  5. Exact 8-band finite-duration (0..35 ms) physical mallet-on-solid contact shockwave profile.
"""

import json
import math
import os
import warnings

import numpy as np
from scipy.io import wavfile
from scipy.signal import find_peaks, medfilt, resample_poly

warnings.filterwarnings("ignore", category=wavfile.WavFileWarning)

SR = 44100
N_BODIES = 8
N_MODES = 96
N_CBANDS = 8
T_EVAL = 1.80

VSCO = ".local/datasets/tecton/raw/vsco/VSCO-2-CE-1.1.0"
OUT_DIR = "content/instruments/Synths/Bronze/data"

BAND_EDGES = [(50.0, 600.0), (600.0, 1800.0), (1800.0, 4500.0), (4500.0, 8500.0), (8500.0, 16200.0)]
CONTACT_FREQS = np.geomspace(180.0, 13000.0, N_CBANDS).astype(np.float32)
CONTACT_Q = 1.6

SOLIDS = [
    (
        0, "bronze_bell", "Bronze Bell", 72,
        [
            os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx_long2_main.wav"),
            os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx_med_main.wav"),
        ],
        {"band_quota": [2, 10, 30, 30, 24], "doublet_split": 1.15, "anti_doublet": True,
         "nl_plate": False, "min_prom": 3.0, "contact_ms": 14.0},
    ),
    (
        1, "tam_tam_gong", "Tam-Tam Gong", 38,
        [
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_ff.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_mf.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_mf_2.wav"),
        ],
        {"band_quota": [20, 20, 22, 20, 14], "doublet_split": 0.65, "anti_doublet": False,
         "nl_plate": True, "soft_swell": True, "min_prom": 2.0, "contact_ms": 24.0},
    ),
    (
        2, "crash_cymbal", "Crash Cymbal", 55,
        [
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_fff_loose.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_ff_tight.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_mp_loose.wav"),
        ],
        {"band_quota": [4, 12, 24, 28, 28], "doublet_split": 0.55, "anti_doublet": False,
         "nl_plate": True, "soft_swell": False, "cymbal_fast_lo": True, "min_prom": 1.5, "contact_ms": 32.0},
    ),
    (
        3, "wind_chimes", "Wind Chimes", 60,
        [
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_desc1.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_slowAsc1.wav"),
        ],
        {"band_quota": [0, 2, 16, 38, 40], "doublet_split": 0.45, "anti_doublet": False,
         "nl_plate": False, "min_prom": 2.5, "contact_ms": 8.0},
    ),
    (
        4, "glockenspiel", "Glockenspiel", 84,
        [
            os.path.join(VSCO, "Percussion/Glock/glock_medium_G5.wav"),
            os.path.join(VSCO, "Percussion/Glock/glock_medium_G4.wav"),
        ],
        {"band_quota": [4, 14, 24, 26, 28], "doublet_split": 0.35, "anti_doublet": False,
         "nl_plate": False, "min_prom": 3.5, "file_shifts": [-7.0, 5.0], "anchor_exact": True, "contact_ms": 10.0},
    ),
    (
        5, "marimba_bar", "Marimba Bar", 72,
        [
            os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_G4_loud_01.wav"),
            os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_B4_loud_01.wav"),
        ],
        {"band_quota": [16, 28, 28, 16, 8], "doublet_split": 0.0, "anti_doublet": False,
         "nl_plate": False, "min_prom": 3.5, "file_shifts": [-7.0, -11.0], "anchor_exact": True, "contact_ms": 22.0},
    ),
    (
        6, "triangle_ring", "Steel Triangle", 79,
        [
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/triangle/1/triangle1_hit_mp.wav"),
            os.path.join(VSCO, "VSCO 1 Percussion/varMetal/triangle/1/triangle1_hit_mp_pt3.wav"),
        ],
        {"band_quota": [0, 6, 22, 32, 36], "doublet_split": 1.0, "anti_doublet": True,
         "nl_plate": False, "min_prom": 4.0, "contact_ms": 10.0},
    ),
    (
        7, "anvil_clang", "Anvil & Brake", 60,
        [
            os.path.join(VSCO, "Percussion/BrakeDrum1_Hammer_v3_Sum.wav"),
            os.path.join(VSCO, "Percussion/BrakeDrum1_Hammer_v1_Sum.wav"),
        ],
        {"band_quota": [6, 24, 26, 22, 18], "doublet_split": 0.85, "anti_doublet": False,
         "nl_plate": False, "fast_clang": True, "min_prom": 3.0, "contact_ms": 16.0},
    ),
]


def load_44k(path, shift_st=0.0):
    sr, d = wavfile.read(path)
    if d.dtype == np.int16: x = d.astype(np.float64) / 32768.0
    elif d.dtype == np.int32: x = d.astype(np.float64) / 2147483648.0
    else: x = d.astype(np.float64)
    if x.ndim > 1: x = x.mean(axis=1)
    pk = float(np.max(np.abs(x)) + 1e-12)
    hits = np.where(np.abs(x) >= pk * 0.03)[0]
    s0 = max(0, int(hits[0]) - int(0.004 * sr)) if len(hits) else 0
    x = x[s0:s0 + int(2.2 * sr)]
    if abs(shift_st) > 1e-4:
        ratio = 2.0 ** (shift_st / 12.0)
        eff_sr = int(round(sr * ratio))
        g = math.gcd(eff_sr, SR)
        x = resample_poly(x, SR // g, eff_sr // g)
    elif sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g)
    x = x - np.mean(x)
    n = int(T_EVAL * SR)
    if len(x) < n: x = np.pad(x, (0, n - len(x)))
    else: x = x[:n]
    rms = float(np.sqrt(np.mean(x ** 2)) + 1e-12)
    return x * (0.15 / rms)


def save_json(path, arr):
    flat = [round(float(v), 6) for v in np.asarray(arr, dtype=np.float64).ravel()]
    with open(path, "w") as f:
        json.dump(flat, f, separators=(",", ":"))


def contact_band_gains_for_dgenlisp():
    gains = np.zeros(N_CBANDS, dtype=np.float64)
    for b in range(N_CBANDS):
        f = float(CONTACT_FREQS[b])
        w = 2.0 * math.pi * f / SR
        sig = math.pi * f / CONTACT_Q
        r = math.exp(-sig / SR)
        a1, a2 = 2.0 * r * math.cos(w), -(r * r)
        y1 = y2 = e = 0.0
        for i in range(1024):
            cur = a1 * y1 + a2 * y2 + (1.0 if i == 0 else 0.0)
            e += cur * cur
            y2, y1 = y1, cur
        gains[b] = 1.0 / math.sqrt(e + 1e-18)
    return gains.astype(np.float32)


def extract_contact_8band(clips):
    """Measure the exact 8-band spectral profile of the first 35 ms physical mallet/hammer contact!"""
    n_c = int(0.038 * SR)
    f = np.fft.rfftfreq(2048, 1.0 / SR)
    win = np.hanning(n_c)
    P = np.zeros_like(f)
    for x in clips:
        seg = np.zeros(2048, dtype=np.float64)
        seg[:n_c] = x[:n_c] * win
        P += np.abs(np.fft.rfft(seg)) ** 2
    P /= len(clips)
    # Integrate power in octave-ish band around each CONTACT_FREQS[b]
    w8 = np.zeros(N_CBANDS, dtype=np.float64)
    for b in range(N_CBANDS):
        fc = float(CONTACT_FREQS[b])
        bm = (f >= fc * 0.72) & (f <= fc * 1.38)
        w8[b] = math.sqrt(float(P[bm].mean()) + 1e-12) if np.any(bm) else 0.0
    w8 = w8 / (float(np.sqrt(np.sum(w8 ** 2))) + 1e-9)
    return w8.astype(np.float32)


def extract_solid_96(clips, anchor_hz, cfg):
    x0 = clips[0]
    n_fft = 65536
    seg = x0[:n_fft] if len(x0) >= n_fft else np.pad(x0, (0, n_fft - len(x0)))
    f = np.fft.rfftfreq(n_fft, 1.0 / SR)
    mag_full = np.abs(np.fft.rfft(seg * np.hanning(n_fft))) + 1e-12

    n_atk = int(0.075 * SR)
    seg_a = np.zeros(n_fft, dtype=np.float64)
    seg_a[:n_atk] = x0[:n_atk] * np.hanning(n_atk)
    mag_atk = np.abs(np.fft.rfft(seg_a)) + 1e-12
    mag_comb = np.maximum(mag_full, 0.45 * mag_atk * (mag_full.max() / (mag_atk.max() + 1e-12)))

    db = 20.0 * np.log10(mag_comb)
    floor = medfilt(db, kernel_size=151)
    prom = np.maximum(0.0, db - floor)

    # Fine 4-window STFT (0..70ms, 70..260ms, 260..700ms, 700..1750ms) for exact fast & slow decay!
    n_stft = 4096
    hop = 256
    fs = np.fft.rfftfreq(n_stft, 1.0 / SR)
    win_s = np.hanning(n_stft)
    P_tot = np.zeros_like(fs)
    e0 = np.zeros_like(fs)
    e1 = np.zeros_like(fs)
    e2 = np.zeros_like(fs)
    e3 = np.zeros_like(fs)
    for x in clips:
        n_f = 1 + (len(x) - n_stft) // hop
        idx = np.arange(n_stft)[None, :] + (np.arange(n_f) * hop)[:, None]
        S = np.abs(np.fft.rfft(x[idx] * win_s[None, :], axis=1))
        t = (np.arange(n_f) * hop + n_stft // 2) / SR
        P_tot += np.mean(S ** 2, axis=0)
        e0 += np.sqrt(np.mean(S[t < 0.08] ** 2, axis=0))
        e1 += np.sqrt(np.mean(S[(t >= 0.08) & (t < 0.28)] ** 2, axis=0))
        e2 += np.sqrt(np.mean(S[(t >= 0.28) & (t < 0.72)] ** 2, axis=0))
        e3 += np.sqrt(np.mean(S[(t >= 0.72)] ** 2, axis=0))
    P_tot = P_tot / len(clips) + 1e-12
    e0, e1, e2, e3 = [v / len(clips) + 1e-9 for v in (e0, e1, e2, e3)]

    bark_edges = np.geomspace(50.0, 16200.0, 25)
    bark_E_tgt = np.zeros(24, dtype=np.float64)
    for b in range(24):
        bm = (fs >= bark_edges[b]) & (fs < bark_edges[b + 1])
        bark_E_tgt[b] = float(P_tot[bm].sum()) if np.any(bm) else 1e-12

    dsplit = cfg["doublet_split"]
    n_twins = 22 if dsplit >= 0.8 else (12 if dsplit >= 0.4 else 0)
    quotas = list(cfg["band_quota"])
    q_sum = sum(quotas)
    target_base = N_MODES - n_twins
    base_q = [int(round(q * target_base / q_sum)) for q in quotas]
    while sum(base_q) > target_base:
        base_q[int(np.argmax(base_q))] -= 1
    while sum(base_q) < target_base:
        base_q[int(np.argmax(quotas))] += 1

    pks, _ = find_peaks(prom, prominence=cfg["min_prom"], distance=3)
    selected_bins = []
    if cfg.get("anchor_exact", False):
        selected_bins.append(int(np.argmin(np.abs(f - anchor_hz))))

    for (flo, fhi), q in zip(BAND_EDGES, base_q):
        if q <= 0:
            continue
        bpks = [p for p in pks if flo <= f[p] < fhi and all(abs(p - s) >= 4 for s in selected_bins)]
        bpks.sort(key=lambda p: float(mag_comb[p] * ((prom[p] + 1.0) ** 0.40)), reverse=True)
        chosen = bpks[:q]
        if len(chosen) < q:
            for fq in np.geomspace(flo * 1.02, fhi * 0.98, q * 2):
                if len(chosen) >= q:
                    break
                b0 = int(np.argmin(np.abs(f - fq)))
                lo_i, hi_i = max(1, b0 - 6), min(len(mag_comb) - 1, b0 + 6)
                best_b = lo_i + int(np.argmax(mag_comb[lo_i:hi_i + 1]))
                if all(abs(best_b - s) >= 5 for s in selected_bins + chosen):
                    chosen.append(best_b)
        selected_bins.extend(chosen)

    nl_plate = cfg["nl_plate"]
    soft_swell = cfg.get("soft_swell", False)
    cymbal_fast_lo = cfg.get("cymbal_fast_lo", False)
    fast_clang = cfg.get("fast_clang", False)
    anti_dbl = cfg.get("anti_doublet", False)

    modes = []  # [freq, w_raw, loss, shimmer_w, low_tap, pan_dir, sign]
    for i, p in enumerate(selected_bins):
        fk = float(f[p])
        a0 = float(np.interp(fk, fs, e0))
        a1 = float(np.interp(fk, fs, e1))
        a2 = float(np.interp(fk, fs, e2))
        a3 = float(np.interp(fk, fs, e3))

        sig_01 = math.log(max(a0, 1e-9) / max(a1, 1e-9)) / 0.14
        sig_12 = math.log(max(a1, 1e-9) / max(a2, 1e-9)) / 0.30
        sig_23 = math.log(max(a2, 1e-9) / max(a3, 1e-9)) / 0.72

        if fast_clang:
            # Anvil / Brake Drum decays rapidly in 50-300 ms!
            sig = max(sig_01 * 0.85, sig_12, 8.0)
        elif a1 < a0 * 0.25:
            # Fast attack knock partial (Marimba wood knock, Glock upper click, Cymbal low thud!)
            sig = max(sig_01 * 1.05, sig_12, 10.0)
        elif a1 > a0 * 0.90:
            # Swelling shimmer or slow beating mode
            sig = max(0.30, 0.35 * max(sig_12, 0.0) + 0.65 * max(sig_23, 0.0))
        else:
            sig = max(0.28, 0.40 * max(sig_12, 0.0) + 0.60 * max(sig_23, 0.0))

        if cymbal_fast_lo and fk < 1400.0:
            sig = max(sig, 11.0)
        sig = float(np.clip(sig, 0.28, 90.0))

        w_raw = float((mag_comb[p] ** 1.35) * ((prom[p] + 1.0) ** 0.25))
        sh_w = float(mag_comb[p] * 0.30) if fk >= 1800.0 else 0.0
        lo_tap = float(mag_comb[p]) if fk <= 950.0 else 0.0
        # Bipolar physical mode-shape sign (breaks coherent t=0 electronic click!)
        sgn = 1.0 if ((i * 7 + 3) % 2 == 0) else -1.0
        modes.append([fk, w_raw, sig, sh_w, lo_tap, 1.0 if (i % 2 == 0) else -1.0, sgn])

    # Add sub-2.5 Hz beating doublet twins!
    # On anti_doublet solids (Bronze Bell, Steel Triangle), excite twin B with OPPOSITE SIGN (-sgn)
    # so sin(w1*t) - sin(w2*t) naturally blooms and beats organically at df ~ 1-2 Hz!
    if n_twins > 0:
        rank_tw = sorted(range(len(modes)), key=lambda i: modes[i][1] / math.sqrt(modes[i][2]), reverse=True)
        added = 0
        for ti in rank_tw:
            if added >= n_twins or len(modes) >= N_MODES:
                break
            fk, w_raw, sig, sh_w, lo_tap, _, sgn = modes[ti]
            if sig > 18.0:
                continue
            df = dsplit * (0.90 + 0.00028 * fk)
            if fk + df < 16800.0:
                modes[ti][1] = w_raw * 0.52
                modes[ti][5] = -1.0
                twin_sgn = (-sgn) if anti_dbl else sgn
                modes.append([fk + df, w_raw * 0.48, sig * 1.03, sh_w * 0.5, lo_tap * 0.5, +1.0, twin_sgn])
                added += 1

    while len(modes) < N_MODES:
        modes.append([min(16000.0, anchor_hz * (2.0 + 0.2 * len(modes))), 1e-9, 25.0, 0.0, 0.0, 1.0, 1.0])
    modes = modes[:N_MODES]
    modes.sort(key=lambda m: m[0])

    freqs = np.array([m[0] for m in modes], dtype=np.float64)
    w_raw = np.array([m[1] for m in modes], dtype=np.float64)
    losses = np.array([m[2] for m in modes], dtype=np.float64)
    shimmer = np.array([m[3] for m in modes], dtype=np.float64)
    low_tap = np.array([m[4] for m in modes], dtype=np.float64)
    pdirs = np.array([m[5] for m in modes], dtype=np.float64)
    signs = np.array([m[6] for m in modes], dtype=np.float64)

    # Exact closed-form Parseval Bark-band energy calibration
    gains = np.zeros(N_MODES, dtype=np.float64)
    ef = (1.0 - np.exp(-2.0 * losses * T_EVAL)) / (4.0 * losses)
    for b in range(24):
        bm = (freqs >= bark_edges[b]) & (freqs < bark_edges[b + 1])
        if not np.any(bm):
            continue
        ws = w_raw[bm]
        frac = (ws ** 2) / (np.sum(ws ** 2) + 1e-18)
        E_mode = bark_E_tgt[b] * frac
        gains[bm] = np.sqrt(np.maximum(E_mode / np.maximum(ef[bm], 1e-9), 0.0))

    if soft_swell:
        hi_m = freqs >= 1800.0
        shimmer[hi_m] = gains[hi_m] * (1.0 + 0.7 * (freqs[hi_m] / 8000.0))
        gains[hi_m] *= 0.25
    elif nl_plate:
        hi_m = freqs >= 1600.0
        shimmer[hi_m] = gains[hi_m] * (1.0 + 1.0 * (freqs[hi_m] / 7000.0))

    rad_energy = float(np.sum((gains ** 2) * ef) + 1e-18)
    gains = (gains / math.sqrt(rad_energy) * 0.85) * signs

    if shimmer.max() > 1e-9:
        sh_rad = float(np.sum((shimmer ** 2) * ef) + 1e-18)
        shimmer = (shimmer / math.sqrt(sh_rad) * 1.15) * signs
    if low_tap.max() > 1e-9:
        low_tap = low_tap / (float(np.sqrt(np.sum(low_tap ** 2))) + 1e-9)

    ratios = (freqs / anchor_hz).astype(np.float32)
    ks = np.arange(N_MODES, dtype=np.float32)
    pan = pdirs * np.minimum(0.75, 0.25 + 0.50 * (ks / N_MODES))
    pan_l = (np.cos((pan + 1.0) * 0.25 * math.pi) * math.sqrt(2.0)).astype(np.float32)
    pan_r = (np.sin((pan + 1.0) * 0.25 * math.pi) * math.sqrt(2.0)).astype(np.float32)
    return (
        ratios,
        losses.astype(np.float32),
        gains.astype(np.float32),
        shimmer.astype(np.float32),
        low_tap.astype(np.float32),
        pan_l,
        pan_r,
    )


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    R = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    L = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    G = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    SH = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    LT = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    PL = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    PR = np.zeros((N_BODIES, N_MODES), dtype=np.float32)
    CW = np.zeros((N_BODIES, N_CBANDS), dtype=np.float32)
    CTAU = np.zeros(N_BODIES, dtype=np.float32)

    meta = []
    print("ID Name           | f_ref   | f_max  | n>=6.5k | G(lo/mid/hi)    | L_med | c_ms")
    print("-" * 86)

    for bid, slug, sname, midi, files, cfg in SOLIDS:
        anchor_hz = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
        shifts = cfg.get("file_shifts", [0.0] * len(files))
        clips = [load_44k(p, sh) for p, sh in zip(files, shifts)]
        r, l, g, sh, lt, pl, pr = extract_solid_96(clips, anchor_hz, cfg)
        cw = extract_contact_8band(clips)
        R[bid], L[bid], G[bid], SH[bid], LT[bid], PL[bid], PR[bid], CW[bid] = r, l, g, sh, lt, pl, pr, cw
        CTAU[bid] = cfg["contact_ms"] * 0.001

        f = r * anchor_hz
        n_hi = int((f >= 6500.0).sum())
        gn = float(np.sqrt(np.sum(g ** 2)) + 1e-9)
        glo = float(np.sqrt(np.sum(g[f < 1500] ** 2)) / gn)
        gmid = float(np.sqrt(np.sum(g[(f >= 1500) & (f < 6500)] ** 2)) / gn)
        ghi = float(np.sqrt(np.sum(g[f >= 6500] ** 2)) / gn)
        print(f"{bid:2d} {sname:14s} | {anchor_hz:6.1f}Hz | {f.max():6.0f} | {n_hi:7d} | {glo:.2f}/{gmid:.2f}/{ghi:.2f} | {float(np.median(l)):5.2f} | {cfg['contact_ms']:4.0f}")

        meta.append({
            "id": bid, "slug": slug, "short_name": sname, "anchor_midi": midi,
            "anchor_hz": round(anchor_hz, 2), "contact_ms": cfg["contact_ms"],
            "train_files": [os.path.basename(f) for f in files],
        })

    save_json(os.path.join(OUT_DIR, "body_ratios.json"), R)
    save_json(os.path.join(OUT_DIR, "body_log_ratios.json"), np.log(np.maximum(0.15, R)))
    save_json(os.path.join(OUT_DIR, "body_losses.json"), L)
    save_json(os.path.join(OUT_DIR, "body_log_losses.json"), np.log(np.maximum(0.20, L)))
    save_json(os.path.join(OUT_DIR, "body_gains.json"), G)
    save_json(os.path.join(OUT_DIR, "body_shimmer.json"), SH)
    save_json(os.path.join(OUT_DIR, "body_low_tap.json"), LT)
    save_json(os.path.join(OUT_DIR, "body_pan_l.json"), PL)
    save_json(os.path.join(OUT_DIR, "body_pan_r.json"), PR)
    save_json(os.path.join(OUT_DIR, "body_contact_w.json"), CW)
    save_json(os.path.join(OUT_DIR, "body_contact_tau.json"), CTAU)
    save_json(os.path.join(OUT_DIR, "contact_freqs.json"), CONTACT_FREQS)
    save_json(os.path.join(OUT_DIR, "contact_sigma.json"), (math.pi * CONTACT_FREQS / CONTACT_Q).astype(np.float32))
    save_json(os.path.join(OUT_DIR, "contact_gains.json"), contact_band_gains_for_dgenlisp())

    with open(os.path.join(OUT_DIR, "body_meta.json"), "w") as f:
        json.dump({"instrument": "Bronze", "n_bodies": N_BODIES, "n_modes": N_MODES, "bodies": meta}, f, indent=2)
    print(f"\nExported bipolar Parseval-calibrated 8 x 96-mode + 8-band contact bodies -> {OUT_DIR}/")


if __name__ == "__main__":
    main()
