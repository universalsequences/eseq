#!/usr/bin/env python3
"""Open-loop evaluation: roll every sound out through the KV-cache step path (exactly as the
instrument plays it), render with the reference synth, and score against the original and
against the analysis round trip. Writes WAVs for listening."""
import argparse
import json
import os
import sys

import numpy as np
import torch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tessera_core as tc  # noqa: E402
import train as tr  # noqa: E402
from ceiling import mrstft, original_segment, write_stereo  # noqa: E402
import extract as ex  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ckpt", default=".local/research/tessera/run1/tessera.pt")
    ap.add_argument("--root", default=".local/research/tessera")
    ap.add_argument("--only", nargs="*", default=None)
    ap.add_argument("--wav-dir", default=None)
    ap.add_argument("--seconds", type=float, default=None, help="override rollout length")
    a = ap.parse_args()
    ck = torch.load(a.ckpt, map_location="cpu")
    model = tr.Tessera(ck["n_sounds"])
    model.load_state_dict(ck["model"])
    model.eval()
    meta = json.load(open(os.path.join(a.root, "meta.json")))
    d = np.load(os.path.join(a.root, "features.npz"))
    jobs = ex.collect_jobs(".local/samples.db", ".local/samples", "carsonbeats", "instruments")
    paths = {t: p for p, _, t in jobs}
    wav_dir = a.wav_dir or os.path.join(os.path.dirname(a.ckpt), "eval_wavs")
    os.makedirs(wav_dir, exist_ok=True)
    rows = []
    for i, s in enumerate(meta["sounds"]):
        if a.only and s["title"] not in a.only:
            continue
        n = s["n_frames"] if a.seconds is None else int(a.seconds * tc.SR / tc.HOP)
        sv = torch.zeros(ck["n_sounds"])
        sv[i] = 1.0
        toks = model.generate(sv, n)
        l, r = tc.render(toks.astype(np.float64), s["f0"], s["B"])
        nm = s["title"].replace(".wav", "").replace(" ", "_")
        write_stereo(os.path.join(wav_dir, f"{nm}__3_model.wav"), l, r)
        row = {"title": s["title"]}
        if a.seconds is None:
            L, R = original_segment(paths[s["title"]], s["n_frames"], s["gain"])
            rt = d["tokens"][d["offsets"][i]:d["offsets"][i + 1]]
            l0, r0 = tc.render(rt.astype(np.float64), s["f0"], s["B"])
            write_stereo(os.path.join(wav_dir, f"{nm}__1_original.wav"), L, R)
            write_stereo(os.path.join(wav_dir, f"{nm}__2_roundtrip.wav"), l0, r0)
            row.update(model_mono=mrstft((L + R) / 2, (l + r) / 2), ceil_mono=mrstft((L + R) / 2, (l0 + r0) / 2),
                       model_lvl=float(20 * np.log10(np.sqrt(np.mean(((l + r) / 2) ** 2)) + 1e-9)),
                       orig_lvl=float(20 * np.log10(np.sqrt(np.mean(((L + R) / 2) ** 2)) + 1e-9)))
            print(f"{s['title']:34s} model {row['model_mono']:5.2f} dB  ceiling {row['ceil_mono']:5.2f} dB  "
                  f"level {row['model_lvl']:6.1f} vs {row['orig_lvl']:6.1f}", flush=True)
        rows.append(row)
    if a.seconds is None and rows:
        mm = np.median([r["model_mono"] for r in rows])
        cm = np.median([r["ceil_mono"] for r in rows])
        print(f"median model {mm:.2f} dB, median ceiling {cm:.2f} dB over {len(rows)} sounds")
        json.dump(rows, open(os.path.join(os.path.dirname(a.ckpt), "eval.json"), "w"), indent=1)


if __name__ == "__main__":
    main()
