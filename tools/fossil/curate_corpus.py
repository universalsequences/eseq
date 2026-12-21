"""Curate a balanced 256-recording (16 families x 16) real acoustic corpus for Fossil.

Sources (already downloaded under .local/datasets/tecton/raw/):
  - VSCO-2-CE v1.1.0 (CC0 Public Domain)
  - ESC-50 (CC-BY)

Outputs:
  .local/datasets/fossil/curated_corpus.npz  (audio [256, 32768] @ 22050Hz, f0 [256], family_id [256], ...)
  .local/datasets/fossil/curated_manifest.json
"""

import csv
import glob
import json
import os
import re
import numpy as np
import soundfile as sf
from scipy.signal import resample_poly

RAW_DIR = ".local/datasets/tecton/raw"
OUT_DIR = ".local/datasets/fossil"
OUT_NPZ = os.path.join(OUT_DIR, "curated_corpus.npz")
OUT_JSON = os.path.join(OUT_DIR, "curated_manifest.json")

SIM_SR = 22050
SIM_HOP = 256       # 86.13 Hz — exact 1:1 timing with 44100 Hz @hop 512!
N_FRAMES = 128      # 128 * 256 = 32,768 samples = 1.486 s
SIM_LEN = N_FRAMES * SIM_HOP
PER_FAMILY = 16

FAMILIES = [
    ("Cello Arco",    "Bowed Cello & Bass"),       # 0
    ("Violin Trem",   "Bowed Violin & Tremolo"),   # 1
    ("Church Bell",   "Church & Tubular Bells"),   # 2
    ("Tam-Tam Gong",  "Gongs & Cymbal Swells"),    # 3
    ("Wind Chimes",   "Metal Chimes & Shimmer"),   # 4
    ("Marimba Wood",  "Marimba & Xylophone"),      # 5
    ("Snare Wire",    "Snare & Wire Rattle"),      # 6
    ("Timpani Skin",  "Timpani & Membranes"),      # 7
    ("Wood Claves",   "Wood Claves & Blocks"),     # 8
    ("Concert Harp",  "Harp & Plucked Strings"),   # 9
    ("Glass Shatter", "Shattering Glass Foley"),   # 10
    ("Pouring Water", "Pouring Water Stream"),     # 11
    ("Water Drops",   "Water Droplets & Plinks"),  # 12
    ("Fire Crackle",  "Crackling Fire Embers"),    # 13
    ("Hand Saw",      "Hand Saw & Friction"),      # 14
    ("Metal Clang",   "Metal Can & Clanks"),       # 15
]

# Whether each family is strongly pitched (use filename pitch / tight HPS) vs inharmonic/foley
IS_PITCHED = [True, True, True, False, False, True, False, True, False, True, False, False, False, False, False, False]

NOTE_SEMI = {
    "C": 0, "C#": 1, "DB": 1, "D": 2, "D#": 3, "EB": 3, "E": 4,
    "F": 5, "F#": 6, "GB": 6, "G": 7, "G#": 8, "AB": 8, "A": 9,
    "A#": 10, "BB": 10, "B": 11,
}
NOTE_RE = re.compile(r"(?:^|[_\-\s/])([A-Ga-g])([#b]?)([1-6])(?:[_\-\s\.]|$)")


def parse_note_hz(path):
    base = os.path.basename(path)
    m = NOTE_RE.search(base)
    if not m:
        return None
    nm = (m.group(1) + m.group(2)).upper()
    octv = int(m.group(3))
    if nm not in NOTE_SEMI:
        return None
    midi = (octv + 1) * 12 + NOTE_SEMI[nm]
    hz = 440.0 * (2.0 ** ((midi - 69) / 12.0))
    if 55.0 <= hz <= 980.0:
        return float(hz)
    return None


def load_mono_22k(path):
    try:
        x, sr = sf.read(path, dtype="float32", always_2d=True)
    except Exception:
        return None
    if x.shape[0] < 1024:
        return None
    x = x.mean(axis=1)
    if sr != SIM_SR:
        g = np.gcd(sr, SIM_SR)
        x = resample_poly(x, SIM_SR // g, sr // g).astype(np.float32)
    x = x - float(np.mean(x))
    pk = float(np.max(np.abs(x)))
    if pk < 1e-4 or not np.all(np.isfinite(x)):
        return None
    # Trim leading silence (-32 dB below peak, 4 ms pre-roll)
    idx = np.where(np.abs(x) >= pk * 0.025)[0]
    if len(idx) == 0:
        return None
    start = max(0, int(idx[0]) - int(0.004 * SIM_SR))
    seg = x[start : start + SIM_LEN]
    if len(seg) < SIM_LEN:
        seg = np.pad(seg, (0, SIM_LEN - len(seg)))
    fade = min(132, len(seg))
    seg[-fade:] *= np.linspace(1.0, 0.0, fade, dtype=np.float32)
    pk2 = float(np.max(np.abs(seg)))
    if pk2 < 1e-4:
        return None
    seg = (seg / pk2) * 0.85
    rms = float(np.sqrt(np.mean(seg ** 2)))
    if rms < 0.015:
        return None
    return seg.astype(np.float32)


def estimate_f0(x, path, pitched=True):
    """Acoustic harmonic-comb f0 estimator (immune to Yamaha vs Roland filename octave conventions!)."""
    win = 4096
    best_e = -1.0
    best_seg = x[:win]
    for s in range(0, min(len(x) - win, 16384), 512):
        c = x[s : s + win]
        e = float(np.mean(c * c))
        if e > best_e:
            best_e = e
            best_seg = c
    spec = np.abs(np.fft.rfft(best_seg * np.hanning(len(best_seg))))
    freqs = np.fft.rfftfreq(len(best_seg), 1.0 / SIM_SR)
    if pitched:
        # Harmonic comb over 5 harmonics on a fine log-frequency grid [65..780 Hz]
        cand_f = np.exp(np.linspace(np.log(65.0), np.log(780.0), 420))
        scores = np.zeros_like(cand_f)
        for h in range(1, 6):
            fh = cand_f * h
            mag_h = np.interp(fh, freqs, spec, left=0.0, right=0.0)
            # Weight fundamental strongly so sub-harmonics (f0/2) don't beat true f0!
            w_h = 1.8 if h == 1 else (1.0 / (h ** 0.55))
            scores += w_h * mag_h
        # Penalize sub-harmonics where f0 itself has weak energy compared to 2*f0
        f1_mag = np.interp(cand_f, freqs, spec, left=0.0, right=0.0)
        f2_mag = np.interp(cand_f * 2.0, freqs, spec, left=0.0, right=0.0)
        # If fundamental bin is < 15% of 2nd harmonic, likely a subharmonic ghost
        scores *= np.where(f1_mag < 0.15 * f2_mag, 0.35, 1.0)
        best_f0 = float(cand_f[int(np.argmax(scores))])
        # Refine to exact local FFT peak within +/- 4%
        loc = (freqs >= best_f0 * 0.96) & (freqs <= best_f0 * 1.04)
        if np.any(loc) and spec[loc].max() > 0:
            best_f0 = float(freqs[loc][int(np.argmax(spec[loc]))])
        return float(np.clip(best_f0, 65.0, 820.0))
    # For inharmonic/foley: dominant low-mid spectral peak in [110..440 Hz]
    mask = (freqs >= 110.0) & (freqs <= 440.0)
    return float(np.clip(freqs[mask][int(np.argmax(spec[mask]))], 110.0, 440.0))


def classify_vsco(rel_path):
    p = rel_path.lower()
    if any(b in p for b in ("brass/", "woodwind", "organ/", "piano", "upright", "harpsichord", "trumpet", "trombone", "horn", "tuba", "flute", "oboe", "clarinet", "bassoon")):
        return None
    if ("cello" in p or "contrabass" in p or "double bass" in p) and any(k in p for k in ("sus", "arc", "vib", "long")):
        return 0
    if "violin" in p and any(k in p for k in ("trem", "spic", "sus", "vib", "arc")):
        return 1
    if any(k in p for k in ("tubular", "nepalese", "church", "bell")) and not any(x in p for x in ("cowbell", "sleigh", "agogo")):
        return 2
    if any(k in p for k in ("gong", "tam", "cymb", "crash", "ride", "swell")):
        return 3
    if any(k in p for k in ("chime", "triangle", "glock", "bar chime", "wind chime", "celesta")):
        return 4
    if any(k in p for k in ("marimba", "xylophone")):
        return 5
    if any(k in p for k in ("snare", "rattle", "cabasa", "tambourine")):
        return 6
    if any(k in p for k in ("timp", "tom", "frame", "bodhran", "bassdrum", "bass drum", "surdo")):
        return 7
    if any(k in p for k in ("clave", "woodblock", "wood block", "castanet", "temple")):
        return 8
    if "harp" in p or "pizz" in p:
        return 9
    if any(k in p for k in ("anvil", "metal", "brake")):
        return 15
    return None


ESC_MAP = {
    "church_bells":   2,
    "glass_breaking": 10,
    "pouring_water":  11,
    "water_drops":    12,
    "crackling_fire": 13,
    "hand_saw":       14,
    "can_opening":    15,
}


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    rng = np.random.default_rng(1337)

    buckets = {i: [] for i in range(len(FAMILIES))}

    # 1. Scan VSCO-2-CE
    vsco_root = os.path.join(RAW_DIR, "vsco")
    for wpath in sorted(glob.glob(os.path.join(vsco_root, "**", "*.wav"), recursive=True)):
        rel = os.path.relpath(wpath, vsco_root)
        fi = classify_vsco(rel)
        if fi is not None:
            buckets[fi].append(("VSCO-2-CE", rel, wpath))

    # 2. Scan ESC-50
    esc_root = os.path.join(RAW_DIR, "esc50", "ESC-50-master")
    with open(os.path.join(esc_root, "meta", "esc50.csv")) as f:
        for row in csv.DictReader(f):
            cat = row["category"]
            if cat in ESC_MAP:
                fi = ESC_MAP[cat]
                wpath = os.path.join(esc_root, "audio", row["filename"])
                if os.path.exists(wpath):
                    buckets[fi].append(("ESC-50", f"{cat}/{row['filename']}", wpath))

    audios, f0s, fam_ids, titles, sources = [], [], [], [], []
    per_fam_counts = {}

    for fi, (short_nm, full_nm) in enumerate(FAMILIES):
        cands = list(buckets[fi])
        rng.shuffle(cands)
        # Prefer diverse filenames/registers
        picked = 0
        for src, title, wpath in cands:
            if picked >= PER_FAMILY:
                break
            seg = load_mono_22k(wpath)
            if seg is None:
                continue
            f0 = estimate_f0(seg, wpath, pitched=IS_PITCHED[fi])
            audios.append(seg)
            f0s.append(f0)
            fam_ids.append(fi)
            titles.append(title)
            sources.append(src)
            picked += 1
        per_fam_counts[short_nm] = picked
        print(f"  [{fi:2d}] {short_nm:14s} ({full_nm:24s}): {picked:2d}/{len(cands):4d} recordings")

    audios = np.stack(audios, axis=0)
    f0s = np.array(f0s, dtype=np.float32)
    fam_ids = np.array(fam_ids, dtype=np.int64)

    np.savez_compressed(
        OUT_NPZ,
        audio=audios,
        f0=f0s,
        family_id=fam_ids,
        short_names=np.array([f[0] for f in FAMILIES]),
        full_names=np.array([f[1] for f in FAMILIES]),
        is_pitched=np.array(IS_PITCHED, dtype=np.bool_),
        titles=np.array(titles),
        sources=np.array(sources),
    )
    manifest = {
        "n_recordings": int(len(audios)),
        "sample_rate": SIM_SR,
        "sim_hop": SIM_HOP,
        "n_frames": N_FRAMES,
        "families": [
            {"id": i, "short_name": FAMILIES[i][0], "full_name": FAMILIES[i][1], "pitched": IS_PITCHED[i], "count": per_fam_counts[FAMILIES[i][0]]}
            for i in range(len(FAMILIES))
        ],
    }
    with open(OUT_JSON, "w") as f:
        json.dump(manifest, f, indent=2)
    print(f"\nSaved {len(audios)} real recordings -> {OUT_NPZ} (shape={audios.shape})")


if __name__ == "__main__":
    main()
