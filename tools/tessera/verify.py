#!/usr/bin/env python3
"""Compile Tessera's dsp.lisp to a standalone dylib and check it against the torch reference.

  parity : the dylib's token stream (exposed via debug outputs) vs Tessera.generate()
  render : one note per sound -> WAVs + mrstft against the original sample

Run with the torch Python from the repo root:
  ~/opt/miniconda3/bin/python tools/tessera/verify.py --ckpt .local/research/tessera/run2/tessera.pt
"""
import argparse
import json
import os
import sys
import time

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "..", "mnemosyne"))
import tessera_core as tc  # noqa: E402
import verify_v2 as vv  # noqa: E402

INST = os.path.abspath("content/instruments/Synths/Tessera")
PINNED = os.path.abspath("crates/sequencer/tools/DGenLisp-macos-arm64.dist/dgenlisp-macos-arm64/DGenLisp")
vv.DSP_PATH = os.path.join(INST, "dsp.lisp")
vv.ASSET_BASE = INST
vv.DGEN_TOOL = os.environ.get("ESEQ_DGENLISP_TOOL", PINNED)

DEBUG_SRC = """
(out (sum amp-lo-r) 4 @name dbg_amp)
(out (sum pdev-r) 5 @name dbg_pdev)
(out (sum (shrink out-tok @ranges [0:1,0:1])) 6 @name dbg_tok0)
(out (sum (shrink out-tok @ranges [0:1,64:65])) 7 @name dbg_cos0)
(out cur-step 8 @name dbg_step)
(out mid 9 @name dbg_mid)
"""


def note_fn_factory(f0, gate_frames, vel=1.0):
    def fn(start, n, gate, pitch, velb, trig, s):
        pitch[:n] = f0
        velb[:n] = vel
        idx = np.arange(start, start + n)
        gate[:n] = (idx < gate_frames).astype(np.float32)
        trig[:n] = (idx < 64).astype(np.float32)
    return fn


def render_note(synth, sound, f0, seconds, gate_s, extra=None):
    synth.reset_state()
    synth.set_param("sound_a", sound)
    synth.set_param("sound_b", sound)
    synth.set_param("morph", 0.0)
    for k, v in (extra or {}).items():
        synth.set_param(k, v)
    n = int(seconds * vv.SR)
    left, right, wall, blocks = synth.render_events(n, note_fn_factory(f0, int(gate_s * vv.SR)))
    return left, right, wall / max(blocks, 1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--debug", action="store_true")
    ap.add_argument("--sounds", default="all")
    ap.add_argument("--out", default=".local/research/tessera/dylib")
    ap.add_argument("--seconds", type=float, default=0.0, help="0 = original sample length")
    ap.add_argument("--transpose", type=float, default=0.0, help="semitones from the analysed pitch")
    ap.add_argument("--set", action="append", default=[], help="param=value, repeatable (e.g. evolve=1.8)")
    ap.add_argument("--sweep", default=None, help="knob test: param=v1,v2,... renders each and scores it against the default render")
    a = ap.parse_args()
    meta = json.load(open(".local/research/tessera/meta.json"))["sounds"]
    os.makedirs(a.out, exist_ok=True)
    build = os.path.join(a.out, "build")
    dylib, manifest = vv.compile_standalone(build, DEBUG_SRC if a.debug else "", name="tessera")
    synth = vv.CompiledSynth(dylib, manifest)
    outs = {o["name"]: o["channel"] for o in manifest["outputs"]}
    print("outputs:", outs)
    sel = range(len(meta)) if a.sounds == "all" else [int(x) for x in a.sounds.split(",")]
    from ceiling import mrstft, original_segment, write_stereo
    import extract as ex
    by_title = {t: p for p, _, t in ex.collect_jobs(".local/samples.db", ".local/samples", "carsonbeats", "instruments")}
    rows = []
    for i in sel:
        s = meta[i]
        f0 = s["f0"] * 2.0 ** (a.transpose / 12.0)   # analysed pitch by default: like-for-like comparison
        dur = a.seconds or min(s["n_frames"] * tc.HOP / tc.SR, 6.0)
        t0 = time.time()
        if a.debug:
            synth.reset_state()
            synth.set_param("sound_a", i)
            synth.set_param("sound_b", i)
            n = int(dur * vv.SR)
            # re-run with all outputs captured
            in_bufs = [np.zeros(vv.BLOCK, np.float32) for _ in range(synth.n_inputs)]
            out_bufs = [np.zeros(vv.BLOCK, np.float32) for _ in range(synth.n_outputs)]
            import ctypes
            ip = (ctypes.POINTER(ctypes.c_float) * synth.n_inputs)(*[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in in_bufs])
            op = (ctypes.POINTER(ctypes.c_float) * synth.n_outputs)(*[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in out_bufs])
            rec = np.zeros((synth.n_outputs, n), np.float32)
            fn = note_fn_factory(f0, n)
            pos = 0
            while pos < n:
                m = min(vv.BLOCK, n - pos)
                for b in in_bufs:
                    b[:] = 0
                fn(pos, m, in_bufs[0], in_bufs[1], in_bufs[2], in_bufs[3], synth)
                synth.process_fn(ip, op, m, ctypes.byref(synth.mem), ctypes.byref(synth.ctx), None)
                for c in range(synth.n_outputs):
                    rec[c, pos:pos + m] = out_bufs[c][:m]
                pos += m
            for name, ch in outs.items():
                v = rec[ch]
                print(f"  {name:10s} nan={np.isnan(v).sum():6d} min={np.nanmin(v):+.4g} max={np.nanmax(v):+.4g} @hop0..3 {v[[0, 255, 511, 1023]]}")
            continue
        extra = {k: float(v) for k, v in (kv.split("=") for kv in a.set)}
        if a.sweep:
            pname, vals = a.sweep.split("=")
            L0, R0, _ = render_note(synth, i, f0, dur, dur - 0.05, extra)
            name = s["title"].replace(".wav", "")
            write_stereo(os.path.join(a.out, f"{name}__{pname}_default.wav"), L0, R0)
            line = []
            for v in vals.split(","):
                Lv, Rv, _ = render_note(synth, i, f0, dur, dur - 0.05, {**extra, pname: float(v)})
                write_stereo(os.path.join(a.out, f"{name}__{pname}_{v}.wav"), Lv, Rv)
                lv = 20 * np.log10(np.sqrt(np.mean((Lv + Rv) ** 2) / 4) + 1e-9)
                line.append(f"{v}: {mrstft(0.5 * (L0 + R0), 0.5 * (Lv + Rv)):5.2f} dB ({lv:+.1f} dBFS)")
            print(f"{i:3d} {name:24s} {pname} vs default -> " + "  ".join(line), flush=True)
            continue
        L, R, us = render_note(synth, i, f0, dur, dur - 0.05, extra)
        n_fr = int(round(dur * tc.SR / tc.HOP))
        ol, orr = original_segment(by_title[s["title"]], n_fr, s["gain"])
        m = min(len(L), len(ol))
        mono = mrstft(0.5 * (L[:m] + R[:m]), 0.5 * (ol[:m] + orr[:m]))
        name = s["title"].replace(".wav", "")
        write_stereo(os.path.join(a.out, f"{name}__1_original.wav"), ol, orr)
        write_stereo(os.path.join(a.out, f"{name}__3_dylib.wav"), L, R)
        rows.append(dict(i=i, name=name, mrstft=mono, peak=float(np.max(np.abs(np.stack([L, R])))), us_per_block=us / 1000.0))
        print(f"{i:3d} {name:32s} mrstft {mono:5.2f} dB  peak {rows[-1]['peak']:.3f}  {us / 1e3:7.1f} us/blk  ({time.time() - t0:.1f}s)", flush=True)
    if rows:
        json.dump(rows, open(os.path.join(a.out, "dylib.json"), "w"), indent=1)
        print("median mrstft", float(np.median([r["mrstft"] for r in rows])), " median us/blk", float(np.median([r["us_per_block"] for r in rows])))


if __name__ == "__main__":
    main()
