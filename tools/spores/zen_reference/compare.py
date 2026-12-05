#!/usr/bin/env python3
"""Parity check: content/effects/Spore Halftime against the zen reference.

Compiles the effect with the pinned DGenLisp (through tools/audition), drives
it the way the host does (host_bpm, and host_beat = transport beats mod 8
written at every block start), renders the make_reference.py inputs and
compares with the noise-free zen renders.

  compare.py [--ref DIR] [--signals ...] [--configs ...] [--block 128]
  compare.py --verb       # content/effects/Spore Verb against the zen reverb

Reports, per signal x config: RMS error relative to the reference RMS (dB),
peak absolute error, correlation, the error over the first 250 ms, and the
mean absolute difference of the 50 ms RMS envelopes (dB).

Pass criteria. Without feedback (granular = 0) the port must match sample
for sample: error <= --max-db (default -40 dB). The granular delay feeds its
output back into the reverb at up to 0.875 loop gain, which amplifies
rounding without bound (zen's own graph rendered in float32 instead of
double is already ~0 dB off within 20 ms), so granular configs must match
over the first 250 ms (<= --max-early-db, default -30 dB) and in envelope
(<= --max-env-db, default 1.5 dB).
"""
import argparse
import ctypes
import os
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import signals as S  # noqa: E402

sys.path.insert(0, os.path.join(S.REPO, "tools", "audition"))
os.environ.setdefault("ESEQ_DGENLISP_TOOL", os.path.join(
    S.REPO, "crates", "sequencer", "tools", "DGenLisp-macos-arm64"))
os.environ.setdefault("ESEQ_DGEN_TOOLCHAIN_ROOT", os.path.join(
    S.REPO, "crates", "sequencer", "tools", "dgen-toolchain"))
import audition as A  # noqa: E402

EFFECT = os.path.join(S.REPO, "content", "effects", "Spore Halftime")
VERB = os.path.join(S.REPO, "content", "effects", "Spore Verb")
# The left reverb call in the IR: its audio input (input + feedback) and its
# output, which is 0.5 * mix(audio, reverb, revWet).
VERB_IN, VERB_OUT = "67b277", "703cdc"
DEFAULT_REF = os.path.expanduser("~/.cache/eseq-spores-zen/ref")


class Effect(A.Instrument):
    def render_fx(self, x, params, bpm, block=128):
        """x: (n, 2). Writes host_bpm once and host_beat at every block start,
        as the audio callback does with the transport playing from 0."""
        mem = self.fresh_memory()
        for name, val in params.items():
            mem[self.params[name]["cellId"]] = val
        if "host_bpm" in self.params:
            mem[self.params["host_bpm"]["cellId"]] = bpm
        beat_cell = self.params.get("host_beat", {}).get("cellId")
        blk = min(block, self.max_frames)
        n = len(x)
        ins = [np.zeros(blk, np.float32) for _ in range(self.n_in)]
        outs = [np.zeros(blk, np.float32) for _ in range(self.n_out)]
        P = ctypes.POINTER(ctypes.c_float)
        inptrs = (P * self.n_in)(*[a.ctypes.data_as(P) for a in ins])
        outptrs = (P * self.n_out)(*[a.ctypes.data_as(P) for a in outs])
        li, ri = self.inputs["left"], self.inputs["right"]
        y = np.zeros((n, 2), np.float32)
        for b in range(0, n, blk):
            fr = min(blk, n - b)
            ins[li][:] = 0
            ins[ri][:] = 0
            ins[li][:fr] = x[b:b + fr, 0]
            ins[ri][:fr] = x[b:b + fr, 1]
            if beat_cell is not None:
                beats = b * bpm / (60.0 * self.sample_rate)
                mem[beat_cell] = np.float32(beats % 8.0)
            self.process_fn(inptrs, outptrs, fr, mem.ctypes.data_as(ctypes.c_void_p),
                            ctypes.byref(self.context), None)
            y[b:b + fr, 0] = outs[0][:fr]
            y[b:b + fr, 1] = outs[1][:fr]
        return y


def effect_params(cfg, div=2):
    return {"halftime": cfg["ht"], "granular": cfg["gd"], "reverse": cfg["rv"],
            "reverse_wet": cfg["rvw"], "flanger": cfg["fl"],
            "delay_div": 1.0 if div == 3 else 0.0, "random": 0.0}


def err_db(y, ref):
    rr = np.sqrt((ref ** 2).mean()) + 1e-12
    return float(20 * np.log10(np.sqrt(((y - ref) ** 2).mean()) / rr + 1e-12))


def envelope_db(x, frame):
    n = len(x) // frame
    rms = np.sqrt((x[:n * frame].reshape(n, frame, -1) ** 2).mean(axis=(1, 2)))
    return 20 * np.log10(rms + 1e-6)


def metrics(y, ref, sr):
    n = min(len(y), len(ref))
    y, ref = y[:n].astype(np.float64), ref[:n].astype(np.float64)
    early = int(0.25 * sr)
    corr = float(np.corrcoef(y.ravel(), ref.ravel())[0, 1]) if y.std() > 0 and ref.std() > 0 else 1.0
    env_r, env_y = envelope_db(ref, int(0.05 * sr)), envelope_db(y, int(0.05 * sr))
    loud = env_r > env_r.max() - 40          # ignore the silent gaps
    env = float(np.abs(env_y - env_r)[loud].mean()) if loud.any() else 0.0
    return {"db": err_db(y, ref), "peak": float(np.abs(y - ref).max()), "corr": corr,
            "early": err_db(y[:early], ref[:early]), "env": env}


def check_verb(a):
    """Spore Verb is the halftime graph's reverb alone. Probe the left
    reverb call's input and output in zen renders (granular delay on, so the
    wet path is audible), run Spore Verb on that input with the matching
    controls and compare with twice the output (Spores mixes it at half)."""
    import math
    import subprocess
    import tempfile
    fx = Effect(VERB, sample_rate=a.sr, max_frames=512)
    x = S.SIGNALS["drums"](a.sr, a.bpm).astype(np.float32)
    failed = []
    with tempfile.TemporaryDirectory() as tmp:
        inp = os.path.join(tmp, "in.f32")
        x.tofile(inp)
        for gd, fl in ((0.1, 0.5), (0.4, 0.0), (0.4, 1.0)):
            probe = os.path.join(tmp, "probe.f32")
            subprocess.run(["node", os.path.join(HERE, "render.mjs"), "--in", inp, "--out", probe,
                            "--sr", str(a.sr), "--bpm", str(a.bpm), "--gd", str(gd), "--fl", str(fl),
                            "--no-noise", "--probe", f"{VERB_IN},{VERB_OUT}"],
                           check=True, stdout=subprocess.DEVNULL)
            io = np.fromfile(probe, np.float32).reshape(-1, 2)
            params = {"size": 0.8047703655844507, "flanger": fl, "feedback": 0.83 + 0.2 * gd,
                      "damping": 0.22654983819895225, "mix": math.sqrt(1.25 * gd)}
            y = fx.render_fx(np.stack([io[:, 0], io[:, 0]], 1), params, a.bpm, a.block)
            db = err_db(y[:, 0].astype(np.float64), 2 * io[:, 1].astype(np.float64))
            ok = db <= a.max_verb_db
            failed += [] if ok else [f"gd={gd} fl={fl}"]
            print(f"Spore Verb  feedback {params['feedback']:.2f} flanger {fl:.1f}  "
                  f"err {db:6.1f} dB  {'ok' if ok else 'FAIL'}")
    print("all pass" if not failed else "FAILED: " + " ".join(failed))
    sys.exit(1 if failed else 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ref", default=DEFAULT_REF)
    ap.add_argument("--signals", nargs="*", default=list(S.SIGNALS))
    ap.add_argument("--configs", nargs="*", default=list(S.CONFIGS))
    ap.add_argument("--sr", type=int, default=44100)
    ap.add_argument("--bpm", type=float, default=120.0)
    ap.add_argument("--block", type=int, default=128)
    ap.add_argument("--max-db", type=float, default=-40.0)
    ap.add_argument("--max-early-db", type=float, default=-30.0)
    ap.add_argument("--max-env-db", type=float, default=1.5)
    ap.add_argument("--save", action="store_true", help="write port renders next to the refs")
    ap.add_argument("--verb", action="store_true", help="check Spore Verb instead")
    ap.add_argument("--max-verb-db", type=float, default=-50.0)
    a = ap.parse_args()
    if a.verb:
        check_verb(a)
    fx = Effect(EFFECT, sample_rate=a.sr, max_frames=512)
    failed = []
    print(f"{'signal':9s} {'config':16s} {'err dB':>7s} {'peak':>8s} {'corr':>7s} "
          f"{'250ms dB':>9s} {'env dB':>7s}")
    for sig in a.signals:
        d = os.path.join(a.ref, sig)
        x = np.fromfile(os.path.join(d, "in.f32"), np.float32).reshape(-1, 2)
        for name in a.configs:
            ref = np.fromfile(os.path.join(d, name + "-nonoise.f32"), np.float32).reshape(-1, 2)
            y = fx.render_fx(x, effect_params(S.CONFIGS[name]), a.bpm, a.block)
            if a.save:
                y.tofile(os.path.join(d, name + "-port.f32"))
                S.write_wav(os.path.join(d, name + "-port.wav"), y, a.sr)
            m = metrics(y, ref, a.sr)
            if S.CONFIGS[name]["gd"] > 0:
                ok = m["early"] <= a.max_early_db and m["env"] <= a.max_env_db
            else:
                ok = m["db"] <= a.max_db
            if not ok:
                failed.append(f"{sig}/{name}")
            print(f"{sig:9s} {name:16s} {m['db']:7.1f} {m['peak']:8.5f} {m['corr']:7.4f} "
                  f"{m['early']:9.1f} {m['env']:7.2f}  {'ok' if ok else 'FAIL'}")
    print("all pass" if not failed else "FAILED: " + " ".join(failed))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
