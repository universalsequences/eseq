"""Curate a balanced ~240-recording real acoustic corpus from open datasets (VSCO-2-CE CC0 + ESC-50 CC).

Outputs:
  .local/datasets/tecton/curated_corpus.npz  (audio [N, 32768] @ 22050Hz, f0 [N], family_id [N], ...)
  .local/datasets/tecton/curated_manifest.json
"""

import csv
import glob
import json
import os
import zipfile
import numpy as np
import soundfile as sf
from scipy.signal import resample_poly

RAW_DIR = ".local/datasets/tecton/raw"
OUT_NPZ = ".local/datasets/tecton/curated_corpus.npz"
OUT_JSON = ".local/datasets/tecton/curated_manifest.json"
SIM_SR = 22050
SIM_LEN = 64 * 512  # 32,768 samples = 1.486s

FAMILY_NAMES = [
    "Bowed Cello & Bass",      # 0
    "Bowed Violin & Tremolo",  # 1
    "Gongs & Cymbal Swells",   # 2
    "Tubular & Church Bells",  # 3
    "Chimes & Metal Shimmer",  # 4
    "Marimba & Wood Bars",     # 5
    "Snare & Wire Rattle",     # 6
    "Timpani & Membranes",     # 7
    "Clacks & Wood Pulses",    # 8
    "Plucked Harp & Pizz",     # 9
    "Glass & Water Foley",     # 10
    "Crackle & Scrape Foley",  # 11
]


def unzip_if_needed(zip_path, dst_dir):
    marker = os.path.join(dst_dir, ".extracted")
    if os.path.exists(marker):
        return
    os.makedirs(dst_dir, exist_ok=True)
    print(f"Extracting {zip_path} -> {dst_dir} ...")
    with zipfile.ZipFile(zip_path, "r") as zf:
        zf.extractall(dst_dir)
    with open(marker, "w") as f:
        f.write("ok\n")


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
    # Trim leading silence to acoustic onset (-34 dB below peak, minus 4 ms pre-roll)
    thresh = pk * 0.02
    idx = np.where(np.abs(x) >= thresh)[0]
    if len(idx) == 0:
        return None
    start = max(0, int(idx[0]) - int(0.004 * SIM_SR))
    seg = x[start : start + SIM_LEN]
    if len(seg) < SIM_LEN:
        seg = np.pad(seg, (0, SIM_LEN - len(seg)))
    # Smooth 6 ms tail fade to avoid boundary click
    fade = min(132, len(seg))
    seg[-fade:] *= np.linspace(1.0, 0.0, fade, dtype=np.float32)
    pk2 = float(np.max(np.abs(seg)))
    if pk2 < 1e-4:
        return None
    seg = (seg / pk2) * 0.85
    # Check active energy (skip ultra-empty clicks)
    if float(np.sqrt(np.mean(seg ** 2))) < 0.012:
        return None
    return seg.astype(np.float32)


def estimate_f0(x):
    """Estimate dominant fundamental or low-register resonant pitch in Hz (55..660 Hz)."""
    # Analyze strongest 2048-sample window (usually attack + early sustain)
    win = 4096
    hop = 1024
    best_e = -1.0
    best_seg = x[:win]
    for s in range(0, min(len(x) - win, 16384), hop):
        c = x[s : s + win]
        e = float(np.mean(c * c))
        if e > best_e:
            best_e = e
            best_seg = c
    w = best_seg * np.hanning(len(best_seg))
    # Harmonic Product Spectrum + autocorrelation blend
    spec = np.abs(np.fft.rfft(w))
    freqs = np.fft.rfftfreq(len(w), 1.0 / SIM_SR)
    # HPS over 3 harmonics for pitched instruments
    hps = spec.copy()
    for h in (2, 3):
        dec = spec[::h]
        hps[: len(dec)] *= dec
    mask = (freqs >= 55.0) & (freqs <= 660.0)
    idx_hps = np.argmax(hps[mask])
    f_hps = float(freqs[mask][idx_hps])
    # Fallback to strongest low-band peak if HPS is flat (unpitched percussion/foley)
    if hps[mask][idx_hps] < 1e-12:
        idx_pk = np.argmax(spec[mask])
        return float(np.clip(freqs[mask][idx_pk], 65.0, 520.0))
    return float(np.clip(f_hps, 55.0, 660.0))


def classify_vsco_path(rel_path):
    p = rel_path.lower()
    if "brass/" in p or "woodwind" in p or "organ/" in p or "piano" in p:
        return None
    if "cello" in p or "contrabass" in p or "double bass" in p or "bass_" in p:
        if "pizz" in p:
            return 9
        if "spic" in p:
            return 1  # brisk bowed articulation in Violin/Tremolo/Spiccato bucket
        return 0
    if "violin" in p or "viola" in p:
        if "pizz" in p:
            return 9
        return 1
    if "harp" in p or "lute" in p or "pizz" in p:
        return 9
    if "gong" in p or "tam" in p or "cymbal" in p or "crash" in p or "susp" in p or "ride" in p:
        return 2
    if "tubular" in p or "nepalesebell" in p or ("bell" in p and "sleigh" not in p):
        return 3
    if "glock" in p or "triang" in p or "chime" in p or "sleigh" in p or "vibraphone" in p or "metal" in p or "anvil" in p:
        return 4
    if "marimba" in p or "xylo" in p:
        return 5
    if "snare" in p or "tambourine" in p or "rattle" in p or "shaker" in p:
        return 6
    if "timpani" in p or "bass drum" in p or "bassdrum" in p or "tom" in p or "bd_" in p or "bdrum" in p or "frame" in p:
        return 7
    if "woodblock" in p or "castanet" in p or "clave" in p or "whip" in p or "slap" in p:
        return 8
    return None


def main():
    vsco_zip = ".local/datasets/tecton/VSCO-2-CE.zip"
    esc_zip = ".local/datasets/tecton/ESC-50.zip"
    vsco_dir = os.path.join(RAW_DIR, "vsco")
    esc_dir = os.path.join(RAW_DIR, "esc50")

    unzip_if_needed(vsco_zip, vsco_dir)
    unzip_if_needed(esc_zip, esc_dir)

    buckets = {i: [] for i in range(len(FAMILY_NAMES))}

    # 1. Collect VSCO-2-CE WAVs (CC0 Public Domain)
    vsco_wavs = sorted(glob.glob(os.path.join(vsco_dir, "**", "*.wav"), recursive=True))
    print(f"Found {len(vsco_wavs)} VSCO-2-CE wav files")
    for wpath in vsco_wavs:
        rel = os.path.relpath(wpath, vsco_dir)
        fam = classify_vsco_path(rel)
        if fam is not None:
            buckets[fam].append(("VSCO-2-CE", rel, wpath))

    # 2. Collect ESC-50 acoustic & foley WAVs (CC-BY)
    esc_csvs = glob.glob(os.path.join(esc_dir, "**", "esc50.csv"), recursive=True)
    if esc_csvs:
        csv_path = esc_csvs[0]
        esc_root = os.path.dirname(os.path.dirname(csv_path))
        audio_dir = os.path.join(esc_root, "audio")
        esc_map = {
            "church_bells": 3,
            "clock_tick": 8,
            "door_wood_knock": 8,
            "glass_breaking": 10,
            "water_drops": 10,
            "pouring_water": 10,
            "crackling_fire": 11,
            "hand_saw": 11,
            "can_opening": 11,
            "rain": 11,
        }
        with open(csv_path, newline="") as f:
            for row in csv.DictReader(f):
                cat = row["category"]
                if cat in esc_map:
                    wpath = os.path.join(audio_dir, row["filename"])
                    if os.path.exists(wpath):
                        buckets[esc_map[cat]].append(("ESC-50", f"{cat}/{row['filename']}", wpath))

    print("\nCandidate pool per acoustic family:")
    for i, name in enumerate(FAMILY_NAMES):
        print(f"  [{i:2d}] {name:24s}: {len(buckets[i]):4d} candidates")

    # Select up to PER_FAM diverse recordings per family (evenly strided across filenames/pitches/articulations)
    PER_FAM = 20
    audios, f0s, fam_ids, titles, sources = [], [], [], [], []

    for fam_i in range(len(FAMILY_NAMES)):
        cands = buckets[fam_i]
        if not cands:
            continue
        # Evenly stride across sorted candidates so we cover full pitch/articulation/category diversity
        step = max(1, len(cands) // (PER_FAM * 2))
        ordered = cands[::step] + [c for c in cands if c not in cands[::step]]
        kept = 0
        for src, rel, wpath in ordered:
            if kept >= PER_FAM:
                break
            seg = load_mono_22k(wpath)
            if seg is None:
                continue
            f0 = estimate_f0(seg)
            audios.append(seg)
            f0s.append(f0)
            fam_ids.append(fam_i)
            titles.append(rel)
            sources.append(src)
            kept += 1

    audios = np.stack(audios, axis=0)
    f0s = np.array(f0s, dtype=np.float32)
    fam_ids = np.array(fam_ids, dtype=np.int64)

    np.savez_compressed(
        OUT_NPZ,
        audio=audios,
        f0=f0s,
        family_id=fam_ids,
        family_names=np.array(FAMILY_NAMES),
        titles=np.array(titles),
        sources=np.array(sources),
    )
    manifest = {
        "n_recordings": int(len(audios)),
        "sr": SIM_SR,
        "length": SIM_LEN,
        "families": [
            {
                "id": i,
                "name": FAMILY_NAMES[i],
                "count": int(np.sum(fam_ids == i)),
                "examples": [titles[j] for j in np.where(fam_ids == i)[0][:4]],
            }
            for i in range(len(FAMILY_NAMES))
        ],
    }
    with open(OUT_JSON, "w") as f:
        json.dump(manifest, f, indent=2)

    print(f"\nWrote {OUT_NPZ}: {len(audios)} real acoustic recordings across {len(FAMILY_NAMES)} families!")
    for fam in manifest["families"]:
        print(f"  [{fam['id']:2d}] {fam['name']:24s}: {fam['count']:2d} kept  (e.g. {fam['examples'][:2]})")


if __name__ == "__main__":
    main()
