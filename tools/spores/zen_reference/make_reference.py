#!/usr/bin/env python3
"""Render the zen golden reference for every signal x config.

Writes <out>/<signal>/in.f32 (+ in.wav) and <out>/<signal>/<config>[-nonoise].f32
(+ .wav). Raw files are interleaved stereo float32.

  make_reference.py [--out DIR] [--sr 44100] [--bpm 120] [--signals ...]
                    [--configs ...] [--no-noise-only]

Each config renders twice: with zen.noise seeded (--seed, C rand) for
listening, and with every noise node replaced by 0 ("-nonoise") for the
sample-level parity check against the eseq port with `random` = 0.
"""
import argparse
import os
import subprocess
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import signals as S  # noqa: E402

DEFAULT_OUT = os.path.expanduser("~/.cache/eseq-spores-zen/ref")


def render(inp, out, sr, bpm, cfg, noise=True, seed=1, div=2):
    cmd = ["node", os.path.join(S.HERE, "render.mjs"), "--in", inp, "--out", out,
           "--sr", str(sr), "--bpm", str(bpm), "--seed", str(seed), "--div", str(div)]
    for k, v in cfg.items():
        cmd += [f"--{k}", str(v)]
    if not noise:
        cmd.append("--no-noise")
    subprocess.run(cmd, check=True)
    return np.fromfile(out, np.float32).reshape(-1, 2)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=DEFAULT_OUT)
    ap.add_argument("--sr", type=int, default=44100)
    ap.add_argument("--bpm", type=float, default=120.0)
    ap.add_argument("--signals", nargs="*", default=list(S.SIGNALS))
    ap.add_argument("--configs", nargs="*", default=list(S.CONFIGS))
    ap.add_argument("--no-noise-only", action="store_true")
    a = ap.parse_args()
    for sig in a.signals:
        d = os.path.join(a.out, sig)
        os.makedirs(d, exist_ok=True)
        x = S.SIGNALS[sig](a.sr, a.bpm)
        inp = os.path.join(d, "in.f32")
        x.astype(np.float32).tofile(inp)
        S.write_wav(os.path.join(d, "in.wav"), x, a.sr)
        for name in a.configs:
            for noise in ([False] if a.no_noise_only else [True, False]):
                stem = name + ("" if noise else "-nonoise")
                y = render(inp, os.path.join(d, stem + ".f32"), a.sr, a.bpm, S.CONFIGS[name], noise)
                S.write_wav(os.path.join(d, stem + ".wav"), y, a.sr)
                rms = np.sqrt((y.astype(np.float64) ** 2).mean())
                print(f"{sig:9s} {stem:24s} rms {rms:.4f} peak {np.abs(y).max():.3f}")


if __name__ == "__main__":
    main()
