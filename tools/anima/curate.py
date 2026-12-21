"""Curate a 36-recording acoustic & expressive performance corpus for Anima.

Includes real studio single-notes AND expressive recorded performances (Katsuya Yokoyama
Shakuhachi flute, Klavins Una Corda piano, studio Grand Piano f/p, Fender Rhodes Mk2,
Solo Cello, Bowed Bass, Alto Sax, Balinese Gamelan Gong, Windchimes, Warehouse Choir,
Classical/Acoustic Guitar, Sitar, Marimba, Vibraphone, Kalimba, Tabla, Plates).
"""

import json
import os
import numpy as np
from scipy.io import wavfile

OUT_DIR = ".local/research/anima"
os.makedirs(OUT_DIR, exist_ok=True)


def wav_info(path):
    if not os.path.exists(path):
        return 0, 0.0
    try:
        sr, data = wavfile.read(path)
        n = data.shape[0]
        return int(sr), n / float(sr)
    except Exception:
        return 0, 0.0


# (name, family, mode_type, exc_kind, hint_midi, match_fn(title_lower, tags_lower, hash_lower))
TARGETS = [
    # --- 1. Keys & Real Acoustic Pianos (6) ---
    ("Grand C3 f",   "keys", "harmonic", "felt_strike", 48,   lambda t, g, h: "2f-048-c3.wav" in t),
    ("Grand C3 p",   "keys", "harmonic", "felt_strike", 48,   lambda t, g, h: "1p-048-c3.wav" in t),
    ("Grand C2 f",   "keys", "harmonic", "felt_strike", 36,   lambda t, g, h: t == "piano-f-c2.wav"),
    ("Una Corda",    "keys", "harmonic", "felt_strike", None, lambda t, g, h: h.startswith("01b349a699")),
    ("Rhodes Mk2",   "keys", "harmonic", "felt_strike", 50,   lambda t, g, h: t == "rhodes-mark-2-d-3.wav"),
    ("Wing Key",     "keys", "harmonic", "felt_strike", 60,   lambda t, g, h: t == "key - wing.wav"),

    # --- 2. Flutes, Winds & Expressive Breath (6) ---
    ("Shakuhachi 1", "wind", "harmonic", "breath", None, lambda t, g, h: h.startswith("a7d334786e")),
    ("Shakuhachi 2", "wind", "harmonic", "breath", None, lambda t, g, h: h.startswith("4f52389159")),
    ("Bamboo Flute", "wind", "harmonic", "breath", None, lambda t, g, h: h.startswith("6854ca3e4c")),
    ("Air Flute",    "wind", "harmonic", "breath", 60,   lambda t, g, h: t == "c4-3.wav" and "flute" in g),
    ("Alto Sax",     "wind", "harmonic", "breath", None, lambda t, g, h: h.startswith("93ee3848bf")),
    ("Choir Improv", "wind", "harmonic", "breath", None, lambda t, g, h: h.startswith("4cf6cbdae9")),

    # --- 3. Bowed & Plucked Strings (6) ---
    ("Solo Cello 1", "string", "harmonic", "bow",   72,   lambda t, g, h: t == "cello1c5.wav"),
    ("Mell Violin",  "string", "harmonic", "bow",   64,   lambda t, g, h: t == "e4-3.wav" and "mellotron" in g),
    ("Bowed Bass",   "string", "harmonic", "bow",   72,   lambda t, g, h: "bowdbass4c5.wav" in t),
    ("Acoust Gtr",   "string", "harmonic", "pluck", 48,   lambda t, g, h: t == "guitar - acoustic.wav"),
    ("Classic Gtr",  "string", "harmonic", "pluck", None, lambda t, g, h: t == "guitar - classical.wav"),
    ("Sitar",        "string", "harmonic", "pluck", 72,   lambda t, g, h: t == "sitar.wav"),

    # --- 4. Wood, Mallets & Tines (6) ---
    ("Marimba",      "wood", "harmonic",   "felt_strike", 60, lambda t, g, h: t == "mallet - marimba.wav"),
    ("Marimba 4",    "wood", "harmonic",   "felt_strike", 72, lambda t, g, h: t == "mallet - marimba 4.wav"),
    ("Vibraphone",   "wood", "harmonic",   "felt_strike", 60, lambda t, g, h: t == "mallet - vibraphone.wav"),
    ("Atonia Vib",   "wood", "harmonic",   "felt_strike", 64, lambda t, g, h: t == "atonia__64.wav"),
    ("Kalimba 2",    "wood", "inharmonic", "pluck",       60, lambda t, g, h: t == "bell - kalimba 2.wav"),
    ("Kalimba 4",    "wood", "inharmonic", "pluck",       60, lambda t, g, h: t == "bell - kalimba 4.wav"),

    # --- 5. Bells, Gongs & Chimes (6) ---
    ("Celeste",      "bell", "inharmonic", "hard_strike", 72,   lambda t, g, h: t == "bell - celeste.wav"),
    ("Glockensp",    "bell", "inharmonic", "hard_strike", 72,   lambda t, g, h: t == "mallet - glockenspiel 4.wav"),
    ("Agogos",       "bell", "inharmonic", "hard_strike", 72,   lambda t, g, h: t == "bell - agogos.wav"),
    ("Gamelan Gong", "bell", "inharmonic", "felt_strike", None, lambda t, g, h: h.startswith("6c2c78928a")),
    ("Windchimes",   "bell", "inharmonic", "hard_strike", None, lambda t, g, h: h.startswith("e72ca27291")),
    ("Goblin Bell",  "bell", "inharmonic", "hard_strike", 84,   lambda t, g, h: t == "bell - goblin.wav"),

    # --- 6. Membranes & Metal Plates (6) ---
    ("Tabla Ge",     "plate", "inharmonic", "membrane", None, lambda t, g, h: "tabla ge hi.wav" in t),
    ("Conga",        "plate", "inharmonic", "membrane", None, lambda t, g, h: "conga steveland 1.wav" in t),
    ("Lo Bongo",     "plate", "inharmonic", "membrane", None, lambda t, g, h: "lo bongo.wav" in t),
    ("Pop Ride",     "plate", "inharmonic", "plate",    None, lambda t, g, h: "pop ride 3 [v3].wav" in t),
    ("Metal Ring",   "plate", "inharmonic", "plate",    None, lambda t, g, h: "hh-metal ringer.wav" in t),
    ("Metal Hit",    "plate", "inharmonic", "plate",    None, lambda t, g, h: t == "metallic madflavor 1.wav"),
]


def main():
    entries = []
    with open(".local/samples.jsonl") as f:
        for line in f:
            r = json.loads(line)
            title = (r.get("title") or "").strip()
            tags = " ".join(str(x).lower() for x in (r.get("tags") or []))
            h = (r.get("hash") or "").strip().lower()
            entries.append((title.lower(), tags, h, title))

    corpus = []
    missing = []
    for name, fam, mtype, ekind, hint, fn in TARGETS:
        best = None
        for tl, gl, h, raw_t in entries:
            if fn(tl, gl, h):
                p = f".local/samples/{h}.wav"
                sr, d = wav_info(p)
                if d >= 0.12:
                    if best is None or d > best[0]:
                        best = (d, sr, p, raw_t, h)
        if best is None:
            missing.append(name)
            print(f"  MISSING: {name}")
        else:
            d, sr, p, title, h = best
            corpus.append({
                "idx": len(corpus),
                "name": name,
                "family": fam,
                "mode_type": mtype,
                "exc_kind": ekind,
                "hint_midi": hint,
                "path": p,
                "sr": sr,
                "title": title,
                "duration_s": round(d, 3),
            })
            print(f"  [{len(corpus)-1:2d}] {name:<13} ({fam:<6}, {mtype:<10}, {ekind:<11}) {d:5.2f}s  <- {title[:42]}")

    if missing:
        raise RuntimeError(f"Missing {len(missing)} samples: {missing}")

    out_path = os.path.join(OUT_DIR, "corpus.json")
    with open(out_path, "w") as f:
        json.dump({"objects": corpus}, f, indent=2)
    print(f"\nCurated {len(corpus)}/36 recordings -> {out_path}")


if __name__ == "__main__":
    main()
