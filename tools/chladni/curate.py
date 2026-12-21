"""Curate a clean, diverse 40-object acoustic & physical sound corpus for Chladni.

Selects real, single-event acoustic recordings from .local/samples/ across 7 physical families:
  1. Keys & Struck Strings (Grand Pianos, Wing, Upright, Rhodes, Wurli)
  2. Plucked Strings (Acoustic/Classical/Steel/Muted Guitar, Sitar, Harpsichord)
  3. Wood & Mallets (Marimba, Vibraphone, Atonia Vibe, Clave, Woodblock)
  4. Bells & Metal Tines (Kalimba, Glockenspiel, Celeste, Agogos, Goblin Bell)
  5. Bowed & Air (Bowed Bass, Mellotron Violin, Flute)
  6. Membranes (Tabla, Bongo, Conga, Tom)
  7. Plates, Cymbals & Metal (Ride, Metal Ringer, Metallic Strike, Trident)

Outputs .local/research/chladni/corpus.json with verified audio paths, pitch/f0, and families.
"""

import json
import os
import re
import numpy as np
from scipy.io import wavfile

OUT_DIR = ".local/research/chladni"
os.makedirs(OUT_DIR, exist_ok=True)


def load_mono(path):
    sr, data = wavfile.read(path)
    if data.ndim > 1:
        x = data.mean(axis=1).astype(np.float32)
    else:
        x = data.astype(np.float32)
    if data.dtype == np.int16:
        x /= 32768.0
    elif data.dtype == np.int32:
        x /= 2147483648.0
    elif data.dtype == np.uint8:
        x = (x - 128.0) / 128.0
    return sr, x


def trim_onset(x, sr):
    pk = float(np.max(np.abs(x)))
    if pk < 1e-4:
        return None
    x = x / pk
    idx = np.where(np.abs(x) > 0.02)[0]
    if len(idx) == 0:
        return None
    start = max(0, int(idx[0]) - int(0.002 * sr))
    return x[start:]


# Curated target rules: (short_label, family, match_fn, prefer_hint_midi_or_None)
# Every rule matches clean single-event recordings from .local/samples.jsonl.
TARGETS = [
    # --- 1. Keys & Struck Strings (7) ---
    ("Grand C3 f", "keys", lambda t, g: "2f-048-c3.wav" in t, 48),
    ("Grand C3 p", "keys", lambda t, g: "1p-048-c3.wav" in t, 48),
    ("Grand A2", "keys", lambda t, g: "piano-p-a2-pa.wav" in t, 45),
    ("Grand A5", "keys", lambda t, g: "piano-f-a5.wav" in t, 81),
    ("Wing Key", "keys", lambda t, g: t == "key - wing.wav", 60),
    ("Upright", "keys", lambda t, g: t == "key - upright.wav", 60),
    ("Rhodes", "keys", lambda t, g: t == "key - rhodes.wav", 60),
    ("Wurli", "keys", lambda t, g: t == "key - wurli.wav", 60),

    # --- 2. Plucked Strings (7) ---
    ("Acoust Gtr", "string", lambda t, g: t == "guitar - acoustic.wav", 48),
    ("Acoust Gtr2", "string", lambda t, g: t == "guitar - acoustic 2.wav", 60),
    ("Classic Gtr", "string", lambda t, g: t == "guitar - classical.wav", 48),
    ("Steel Gtr", "string", lambda t, g: t == "guitar - steel.wav", 60),
    ("Muted Gtr", "string", lambda t, g: t == "guitar - muted.wav", 48),
    ("Sitar", "string", lambda t, g: t == "sitar.wav", 72),
    ("Sitar 3", "string", lambda t, g: t == "sitar 3.wav", 72),
    ("Harpsichrd", "string", lambda t, g: t == "harpsc6.wav", 84),

    # --- 3. Wood & Mallets (7) ---
    ("Marimba", "wood", lambda t, g: t == "mallet - marimba.wav", 60),
    ("Marimba 4", "wood", lambda t, g: t == "mallet - marimba 4.wav", 72),
    ("Marimba 5", "wood", lambda t, g: t == "mallet - marimba 5.wav", 72),
    ("Vibraphone", "wood", lambda t, g: t == "mallet - vibraphone.wav", 60),
    ("Atonia Vib1", "wood", lambda t, g: t == "atonia__64.wav", 64),
    ("Atonia Vib2", "wood", lambda t, g: t == "atonia__77.wav", 77),
    ("Clave", "wood", lambda t, g: t == "55clave.wav", None),
    ("Woodblock", "wood", lambda t, g: "woodblock (goblin).wav" in t, None),

    # --- 4. Bells & Metal Tines (7) ---
    ("Kalimba 2", "bell", lambda t, g: t == "bell - kalimba 2.wav", 60),
    ("Kalimba 4", "bell", lambda t, g: t == "bell - kalimba 4.wav", 60),
    ("Kalimba 6", "bell", lambda t, g: t == "bell - kalimba 6.wav", 72),
    ("Glockensp", "bell", lambda t, g: t == "mallet - glockenspiel 4.wav", 72),
    ("Celeste", "bell", lambda t, g: t == "bell - celeste.wav", 72),
    ("Celeste 2", "bell", lambda t, g: t == "bell - celeste 2.wav", 60),
    ("Agogos", "bell", lambda t, g: t == "bell - agogos.wav", 72),
    ("Goblin Bell", "bell", lambda t, g: t == "bell - goblin.wav", 84),

    # --- 5. Bowed & Air (4) ---
    ("Bowed Bass", "bow", lambda t, g: "bowdbass4c5.wav" in t, 72),
    ("Mell Violin", "bow", lambda t, g: t == "e4-3.wav" and "mellotron" in g, 64),
    ("Mell Str G4", "bow", lambda t, g: t == "g4-3.wav" and "mellotron" in g, 67),
    ("Air Flute", "bow", lambda t, g: t == "c4-3.wav" and "flute" in g, 60),

    # --- 6. Membranes (4) ---
    ("Tabla Ge", "membrane", lambda t, g: "tabla ge hi.wav" in t, None),
    ("Lo Bongo", "membrane", lambda t, g: t == "lo bongo.wav", None),
    ("Conga", "membrane", lambda t, g: "conga steveland 1.wav" in t, None),
    ("Sharp Tom", "membrane", lambda t, g: "sharp m.tom.wav" in t, None),

    # --- 7. Plates, Cymbals & Metal (4) ---
    ("Pop Ride", "plate", lambda t, g: "pop ride 3 [v3].wav" in t, None),
    ("Metal Ring", "plate", lambda t, g: "hh-metal ringer.wav" in t, None),
    ("Metal Hit", "plate", lambda t, g: t == "metallic madflavor 1.wav", None),
    ("Trident", "plate", lambda t, g: "196347__noisecollector__tridents" in t, None),
]


def main():
    entries = []
    with open(".local/samples.jsonl") as f:
        for line in f:
            d = json.loads(line)
            title = str(d.get("title") or "").strip()
            tags = [str(x).lower() for x in (d.get("tags") or [])]
            entries.append((title.lower(), " ".join(tags), d.get("hash"), title))

    picked = []
    missing = []
    for label, fam, fn, midi_hint in TARGETS:
        match = None
        for tl, gl, h, raw_t in entries:
            if fn(tl, gl):
                p = f".local/samples/{h}.wav"
                if os.path.exists(p):
                    sr, x = load_mono(p)
                    xt = trim_onset(x, sr)
                    if xt is not None and len(xt) >= int(0.10 * sr):
                        match = {
                            "name": label,
                            "family": fam,
                            "title": raw_t,
                            "hash": h,
                            "path": p,
                            "sr": int(sr),
                            "dur": round(len(xt) / sr, 3),
                            "midi_hint": midi_hint,
                        }
                        break
        if match:
            picked.append(match)
        else:
            missing.append(label)

    out_path = os.path.join(OUT_DIR, "corpus.json")
    with open(out_path, "w") as f:
        json.dump({"objects": picked}, f, indent=2)
    print(f"Curated {len(picked)}/{len(TARGETS)} physical objects -> {out_path}")
    if missing:
        print("Missing:", missing)
    for i, m in enumerate(picked):
        print(f"  {i:2d} [{m['family']:8s}] {m['name']:13s} dur={m['dur']:4.2f}s sr={m['sr']} ({m['title']})")


if __name__ == "__main__":
    main()
