#!/usr/bin/env python3
"""Round-trip ceiling: render each sound's analysed tokens through the reference synth and
compare with the trimmed, gain-normalised original (multi-resolution log-STFT distance, dB)."""
import json, os, sys, struct
import numpy as np
from concurrent.futures import ProcessPoolExecutor
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tessera_core as tc
import extract as ex

ROOT = ".local/research/tessera"


def mrstft(a, b):
    d = []
    for n in (256, 1024, 4096):
        w = np.hanning(n); h = n // 4
        S = lambda x: 20 * np.log10(np.abs(np.fft.rfft(np.lib.stride_tricks.sliding_window_view(np.pad(x, (n // 2, n // 2)), n)[::h] * w, axis=1)) + 1e-4)
        A, B = S(a), S(b); m = min(len(A), len(B)); A, B = A[:m], B[:m]; mask = A > A.max() - 60
        d.append(np.mean(np.abs(A - B)[mask]))
    return float(np.mean(d))


def original_segment(path, n_frames, gain):
    st = ex.load_stereo(path); mono = st.mean(1)
    nh = len(mono) // 256; fr = mono[: nh * 256].reshape(nh, 256)
    env = np.sqrt((fr * fr).mean(1) + 1e-14); on = int(np.where(env > env.max() * 0.04)[0][0])
    seg = st[on * 256:(on + n_frames) * 256] * gain
    if len(seg) < n_frames * 256:
        seg = np.pad(seg, ((0, n_frames * 256 - len(seg)), (0, 0)))
    return seg[:, 0], seg[:, 1]


def write_stereo(path, l, r):
    m = max(np.abs(l).max(), np.abs(r).max()) + 1e-9
    z = (np.stack([l, r], 1) / m * 0.8 * 32767).astype("<i2").ravel()
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 36 + 2 * len(z)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 2, 44100, 176400, 4, 16) + b"data" + struct.pack("<I", 2 * len(z)) + z.tobytes())


def one(args):
    i, s, toks, path, wav_dir = args
    L, R = original_segment(path, s["n_frames"], s["gain"])
    l, r = tc.render(toks.astype(np.float64), s["f0"], s["B"])
    out = {"title": s["title"], "mono": mrstft((L + R) / 2, (l + r) / 2), "L": mrstft(L, l), "R": mrstft(R, r)}
    if wav_dir:
        nm = s["title"].replace(".wav", "").replace(" ", "_")
        write_stereo(os.path.join(wav_dir, f"{nm}__1_original.wav"), L, R)
        write_stereo(os.path.join(wav_dir, f"{nm}__2_roundtrip.wav"), l, r)
    return out


if __name__ == "__main__":
    d = np.load(os.path.join(ROOT, "features.npz"))
    meta = json.load(open(os.path.join(ROOT, "meta.json")))
    jobs = ex.collect_jobs(".local/samples.db", ".local/samples", "carsonbeats", "instruments")
    by_title = {t: p for p, _, t in jobs}
    wav_dir = os.path.join(ROOT, "ceiling")
    work = [(i, s, d["tokens"][d["offsets"][i]:d["offsets"][i + 1]], by_title[s["title"]], wav_dir) for i, s in enumerate(meta["sounds"])]
    with ProcessPoolExecutor(8) as e:
        res = list(e.map(one, work))
    json.dump(res, open(os.path.join(ROOT, "ceiling.json"), "w"), indent=1)
    for r in sorted(res, key=lambda r: -r["mono"]):
        print(f"{r['title']:34s} mono {r['mono']:5.2f}  L {r['L']:5.2f}  R {r['R']:5.2f}")
    print("median mono %.2f  median L/R %.2f" % (np.median([r["mono"] for r in res]), np.median([(r["L"] + r["R"]) / 2 for r in res])))
