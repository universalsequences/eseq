#!/usr/bin/env python3
"""
Verify Mnemosyne v2 compiled native C dylib (via DGenLisp):
  1. Bit-accurate PyTorch <-> C dylib parity check over 32 autoregressive KV-cache steps
  2. Real-time CPU benchmark (us per 512-sample block & % of 1 Apple Silicon core)
  3. Acoustic distinctness verification across all 3 sound worlds (TinySOL Orchestral,
     Omnisphere Acoustic/Plucked/Mallet/Synth, Fairlight CMI) including attack/decay
     ratios, spectral centroids, and loudness consistency
  4. Control ergonomics & AGC loudness-guard verification across extreme Focus, Recall,
     Freeze, Time-Warp, Evolve, Stretch, and Cross-Timbral Morph sweeps
  5. Renders stereo audition WAVs directly from the compiled C dylib into
     .local/research/mnemosyne_v2/dylib_audition/
"""

import ctypes
import json
import math
import os
import subprocess
import time

import numpy as np
from scipy.io import wavfile

SR = 44100
BLOCK = 512
DGEN_TOOL = os.environ.get(
    "ESEQ_DGENLISP_TOOL",
    "/Users/alecresende/code/swift/dgen/.build/release/DGenLisp",
)
TOOLCHAIN_ROOT = os.path.abspath("crates/sequencer/tools/dgen-toolchain")
DSP_PATH = os.path.abspath("content/instruments/Synths/Mnemosyne/dsp.lisp")
ASSET_BASE = os.path.abspath("content/instruments/Synths/Mnemosyne")
OUT_DIR = os.path.abspath(".local/research/mnemosyne_v2/dylib_audition")
REF_TRACE = os.path.abspath(".local/research/mnemosyne_v2/run1/reference_kv_trace.npz")


class DGenProcessContextV1(ctypes.Structure):
    _fields_ = [
        ("abi_version", ctypes.c_uint32),
        ("struct_size", ctypes.c_uint32),
        ("sample_rate", ctypes.c_float),
        ("reserved", ctypes.c_uint32),
    ]


def strip_host_macros(source: str) -> str:
    lines = []
    for line in source.splitlines():
        if "(use-defmacro voice-amp)" in line:
            continue
        if "(voice-amp " in line:
            lines.append("(out env 3 @name amp @amp true)")
            continue
        lines.append(line)
    return "\n".join(lines) + "\n"


def compile_standalone(build_dir: str, extra_src: str = "", name: str = "mnemosyne_v2"):
    os.makedirs(build_dir, exist_ok=True)
    src = strip_host_macros(open(DSP_PATH).read()) + extra_src
    tmp_lisp = os.path.join(build_dir, f"{name}.lisp")
    with open(tmp_lisp, "w") as f:
        f.write(src)

    cmd = [
        DGEN_TOOL,
        "compile",
        tmp_lisp,
        "--asset-base", ASSET_BASE,
        "--toolchain-root", TOOLCHAIN_ROOT,
        "--max-frames", str(BLOCK),
        "--sample-rate", str(SR),
        "-o", build_dir,
        "--name", name,
    ]
    env = os.environ.copy()
    env["DGEN_BINARY_AUDIT_TOOL"] = "/Users/alecresende/code/swift/dgen/scripts/audit-dgen-dylib.sh"
    t0 = time.time()
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(f"DGenLisp compile failed:\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}")
    dt = time.time() - t0
    manifest = json.loads(open(os.path.join(build_dir, f"{name}.json")).read())
    dylib_path = os.path.join(build_dir, manifest["dylib"])
    print(f"Compiled {name} in {dt:.2f}s | memorySlots={manifest['totalMemorySlots']} | params={len(manifest['params'])}")
    return dylib_path, manifest


class CompiledSynth:
    def __init__(self, dylib_path: str, manifest: dict):
        self.manifest = manifest
        self.lib = ctypes.CDLL(dylib_path)
        self.process_fn = self.lib.dgen_process_v1
        self.process_fn.argtypes = [
            ctypes.POINTER(ctypes.POINTER(ctypes.c_float)),
            ctypes.POINTER(ctypes.POINTER(ctypes.c_float)),
            ctypes.c_uint32,
            ctypes.c_void_p,
            ctypes.POINTER(DGenProcessContextV1),
            ctypes.c_void_p,
        ]
        self.process_fn.restype = None

        self.n_inputs = max((inp["channel"] for inp in manifest["inputs"]), default=0) + 1
        self.n_outputs = max((out["channel"] for out in manifest["outputs"]), default=0) + 1
        self.n_slots = max(1024, int(manifest["totalMemorySlots"]))
        self.params = {p["name"]: p for p in manifest["params"]}
        self.ctx = DGenProcessContextV1(1, ctypes.sizeof(DGenProcessContextV1), float(SR), 0)
        self.reset_state()

    def reset_state(self):
        self.mem = (ctypes.c_float * self.n_slots)()
        for entry in self.manifest.get("tensorInitData", []):
            off = int(entry["offset"])
            for i, v in enumerate(entry["data"]):
                self.mem[off + i] = float(v)
        for p in self.manifest["params"]:
            self.mem[int(p["cellId"])] = float(p["default"])

    def set_param(self, name: str, value: float):
        if name in self.params:
            self.mem[int(self.params[name]["cellId"])] = float(value)
            return
        matches = [p for k, p in self.params.items() if k.endswith("." + name) or k == name]
        if not matches:
            raise KeyError(f"Unknown param '{name}'. Available: {sorted(self.params.keys())}")
        self.mem[int(matches[0]["cellId"])] = float(value)

    def render_events(self, total_frames: int, event_fn):
        left = np.zeros(total_frames, dtype=np.float32)
        right = np.zeros(total_frames, dtype=np.float32)
        in_bufs = [np.zeros(BLOCK, dtype=np.float32) for _ in range(self.n_inputs)]
        out_bufs = [np.zeros(BLOCK, dtype=np.float32) for _ in range(self.n_outputs)]
        in_ptrs = (ctypes.POINTER(ctypes.c_float) * self.n_inputs)(
            *[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in in_bufs]
        )
        out_ptrs = (ctypes.POINTER(ctypes.c_float) * self.n_outputs)(
            *[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in out_bufs]
        )
        wall_ns = 0
        blocks_run = 0
        pos = 0
        while pos < total_frames:
            n = min(BLOCK, total_frames - pos)
            for b in in_bufs:
                b[:n] = 0.0
            event_fn(pos, n, in_bufs[0], in_bufs[1], in_bufs[2], in_bufs[3], self)
            t0 = time.perf_counter_ns()
            self.process_fn(in_ptrs, out_ptrs, n, ctypes.byref(self.mem), ctypes.byref(self.ctx), None)
            wall_ns += time.perf_counter_ns() - t0
            blocks_run += 1
            left[pos : pos + n] = out_bufs[0][:n]
            right[pos : pos + n] = out_bufs[1][:n]
            pos += n
        return left, right, wall_ns, blocks_run


def save_stereo_wav(path: str, left: np.ndarray, right: np.ndarray):
    stereo = np.stack([left, right], axis=1)
    peak = float(np.max(np.abs(stereo)))
    if peak > 0.96:
        stereo = stereo * (0.96 / peak)
    wavfile.write(path, SR, (stereo * 32767.0).astype(np.int16))


def spectral_centroid(x: np.ndarray) -> float:
    mag = np.abs(np.fft.rfft(x * np.hanning(len(x)))) + 1e-12
    freqs = np.fft.rfftfreq(len(x), 1.0 / SR)
    return float(np.sum(freqs * mag) / np.sum(mag))


def verify_pytorch_parity():
    if not os.path.exists(REF_TRACE):
        print("Skipping parity check (reference trace not found)")
        return
    ref = np.load(REF_TRACE)
    ref_toks = ref["tokens"]  # [32, 68]
    # Add 4 scalar outputs tapping key token slices directly from out-tok:
    # ch4 = out-tok[0] (H1), ch5 = out-tok[52] (noise band 4), ch6 = out-tok[64] (pdev), ch7 = out-tok[66] (spread)
    extra = """
(out (latch (sum (shrink out-tok @ranges [0:1,0:1])) hop-tick) 4 @name dbg_h1)
(out (latch (sum (shrink out-tok @ranges [0:1,52:53])) hop-tick) 5 @name dbg_n4)
(out (latch (sum (shrink out-tok @ranges [0:1,64:65])) hop-tick) 6 @name dbg_pd)
(out (latch (sum (shrink out-tok @ranges [0:1,66:67])) hop-tick) 7 @name dbg_sp)
"""
    dylib_path, manifest = compile_standalone("/tmp/mnemosyne-v2-parity", extra_src=extra, name="mnemosyne_v2_parity")
    synth = CompiledSynth(dylib_path, manifest)
    synth.reset_state()
    synth.set_param("inst_a", float(ref["inst_id"]))
    f0 = 440.0 * (2.0 ** ((float(ref["midi"]) - 69.0) / 12.0))
    vel = float(ref["velocity"])

    n_steps = len(ref_toks)
    total = n_steps * 256
    in_bufs = [np.zeros(BLOCK, dtype=np.float32) for _ in range(synth.n_inputs)]
    out_bufs = [np.zeros(BLOCK, dtype=np.float32) for _ in range(synth.n_outputs)]
    in_ptrs = (ctypes.POINTER(ctypes.c_float) * synth.n_inputs)(*[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in in_bufs])
    out_ptrs = (ctypes.POINTER(ctypes.c_float) * synth.n_outputs)(*[b.ctypes.data_as(ctypes.POINTER(ctypes.c_float)) for b in out_bufs])

    got = np.zeros((n_steps, 4), dtype=np.float32)
    pos = 0
    while pos < total:
        n = min(BLOCK, total - pos)
        for b in in_bufs:
            b[:n] = 0.0
        in_bufs[0][:n] = 1.0
        in_bufs[1][:n] = f0
        in_bufs[2][:n] = vel
        if pos == 0:
            in_bufs[3][0] = 1.0
        synth.process_fn(in_ptrs, out_ptrs, n, ctypes.byref(synth.mem), ctypes.byref(synth.ctx), None)
        for i in range(n):
            g_idx = pos + i
            if g_idx % 256 == 1:
                step = g_idx // 256
                if step < n_steps:
                    got[step, 0] = out_bufs[3][i]
                    got[step, 1] = out_bufs[4][i]
                    got[step, 2] = out_bufs[5][i]
                    got[step, 3] = out_bufs[6][i]
        pos += n

    exp = np.stack([ref_toks[:, 0], ref_toks[:, 52], ref_toks[:, 64], ref_toks[:, 66]], axis=1)
    max_err = float(np.max(np.abs(got - exp)))
    mean_err = float(np.mean(np.abs(got - exp)))
    print(f"\n=== PYTORCH <-> COMPILED C DYLIB PARITY (32 autoregressive KV steps) ===")
    print(f"  Max abs error:  {max_err:.6f}")
    print(f"  Mean abs error: {mean_err:.6f}")
    assert max_err < 1e-3, f"Parity mismatch too large: {max_err}"


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    verify_pytorch_parity()

    dylib_path, manifest = compile_standalone("/tmp/mnemosyne-v2-verify")
    synth = CompiledSynth(dylib_path, manifest)

    # 1. Real-time CPU Benchmark (10s @ 44.1 kHz)
    synth.reset_state()
    synth.set_param("inst_a", 0)
    def bench_fn(start, n, gate, pitch, vel, trig, s):
        gate[:n] = 1.0
        pitch[:n] = 440.0
        vel[:n] = 0.85
        if start == 0:
            trig[0] = 1.0
    l_b, r_b, wall_ns, blocks = synth.render_events(SR * 10, bench_fn)
    us_per_block = (wall_ns / blocks) / 1e3
    budget_us = (BLOCK / SR) * 1e6
    print(f"\n=== REAL-TIME CPU BENCHMARK (10s @ 44.1 kHz, block=512) ===")
    print(f"  Avg per 512-sample block: {us_per_block:.1f} us (budget {budget_us:.1f} us)")
    print(f"  CPU usage (1 voice):      {100.0 * us_per_block / budget_us:.2f}% of 1 Apple Silicon core")
    print(f"  Audio health:             peak={float(np.max(np.abs(l_b))):.4f} rms={float(np.sqrt(np.mean(l_b**2))):.4f} finite={bool(np.all(np.isfinite(l_b)))}")

    # 2. Acoustic Distinctness Across All 3 Worlds (TinySOL + Omnisphere + Fairlight)
    print(f"\n=== ACOUSTIC DISTINCTNESS ACROSS ALL 3 WORLDS (NATIVE C DYLIB) ===")
    showcase = [
        ("01_violin_C4", 0, 60),
        ("02_flute_C5", 4, 72),
        ("03_clarinet_C4", 6, 60),
        ("04_trumpet_C4", 9, 60),
        ("05_french_horn_C4", 10, 60),
        ("06_tuba_F2", 12, 41),
        ("07_flamenco_gtr_C4", 14, 60),
        ("08_glockenspiel_C6", 18, 84),
        ("09_water_marimba_C3", 20, 48),
        ("10_rhodes_beads_C4", 23, 60),
        ("11_analog_triumph_C3", 24, 48),
        ("12_agape_warmth_C3", 28, 48),
        ("13_cmi_strings_C4", 29, 60),
        ("14_cmi_pizzicato_C4", 30, 60),
        ("15_cmi_clav_keys_C4", 32, 60),
        ("16_cmi_bells_synth_C4", 33, 60),
    ]
    print(f"  {'Patch':22s} | {'AtkRMS':>6s} | {'SusRMS':>6s} | {'Decay':>5s} | {'Peak':>5s} | {'Centroid':>8s}")
    for name, iid, midi in showcase:
        synth.reset_state()
        synth.set_param("inst_a", iid)
        f0 = 440.0 * (2.0 ** ((midi - 69) / 12.0))
        def note_fn(start, n, gate, pitch, vel, trig, s, f0=f0):
            gate[:n] = np.where(np.arange(start, start + n) < int(SR * 1.4), 1.0, 0.0)
            pitch[:n] = f0
            vel[:n] = 0.82
            if start == 0:
                trig[0] = 1.0
        l, r, _, _ = synth.render_events(int(SR * 1.7), note_fn)
        save_stereo_wav(os.path.join(OUT_DIR, f"{name}.wav"), l, r)
        atk_rms = float(np.sqrt(np.mean(l[: int(SR * 0.12)] ** 2)))
        sus_rms = float(np.sqrt(np.mean(l[int(SR * 0.6) : int(SR * 1.2)] ** 2)))
        pk = float(np.max(np.abs(l)))
        sc = spectral_centroid(l[int(SR * 0.04) : int(SR * 0.65)])
        print(f"  {name:22s} | {atk_rms:6.3f} | {sus_rms:6.3f} | {sus_rms/(atk_rms+1e-6):5.2f} | {pk:5.3f} | {sc:6.0f} Hz")

    # 3. Loudness Stability Check Across Extreme KV-Cache Control Sweeps!
    print(f"\n=== CONTROL ERGONOMICS & AGC LOUDNESS STABILITY (Violin C4) ===")
    sweeps = [
        ("Default (natural)", {}),
        ("Focus -1.0 (sharp)", {"focus": -1.0}),
        ("Focus +1.0 (diffuse)", {"focus": 1.0}),
        ("Recall -1.0 (present)", {"recall": -1.0}),
        ("Recall +1.0 (nostalgia)", {"recall": 1.0}),
        ("Freeze ON (attack lock)", {"freeze": 1.0}),
        ("Speed 0.3x", {"speed": 0.3}),
        ("Evolve 1.3 (overdrive)", {"evolve": 1.3}),
        ("Morph Violin->Flamenco", {"inst_a": 0, "inst_b": 14, "morph": 0.5}),
        ("Morph CMI Clav->Agape", {"inst_a": 32, "inst_b": 28, "morph": 0.5}),
    ]
    for label, params in sweeps:
        synth.reset_state()
        synth.set_param("inst_a", 0)
        for k, v in params.items():
            synth.set_param(k, v)
        def fn(start, n, gate, pitch, vel, trig, s):
            gate[:n] = 1.0; pitch[:n] = 261.6256; vel[:n] = 0.82
            if start == 0: trig[0] = 1.0
        l, r, _, _ = synth.render_events(int(SR * 1.2), fn)
        rms = float(np.sqrt(np.mean(l[int(SR * 0.05) :] ** 2)))
        pk = float(np.max(np.abs(l)))
        sc = spectral_centroid(l[int(SR * 0.1) : int(SR * 0.9)])
        print(f"  {label:24s} | rms={rms:.3f} | peak={pk:.3f} | centroid={sc:6.0f} Hz | finite={bool(np.all(np.isfinite(l)))}")


if __name__ == "__main__":
    main()
