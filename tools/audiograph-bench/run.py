#!/usr/bin/env python3
"""Run the audiograph comparison matrix and write results/<name>.json.

Each configuration runs in its own process (no engine can warm caches or leave
threads behind for the next), the order is shuffled per repetition, and every
engine's rendered audio is checked against the serial reference.

  ./run.py --smoke              # quick sanity pass
  ./run.py                      # full matrix, 3 repetitions
  ./run.py --only mixer --reps 1
  ./run.py --only spec:specs/eseq-17trk-typical.agspec --block 512 \
           --blocks 1000 --modes paced      # replay of a real project block
"""
import argparse
import datetime
import json
import os
import platform
import random
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.join(HERE, "build", "agbench_artefacts", "Release", "agbench")

WORKLOADS = ["mixer", "fm", "chains", "dag"]

# (engine, variant, label)
ENGINES = [
    ("audiograph", "", "audiograph"),
    ("tracktion", "semhyb", "Tracktion Graph (lightweightSemHybrid pool, Tracktion Engine's choice)"),
    ("tracktion", "lwsem", "Tracktion Graph (lightweightSemaphore pool)"),
    ("tracktion", "rt", "Tracktion Graph (realTime pool, the player's default)"),
    ("supernova", "", "supernova (SuperCollider's dsp_thread_queue)"),
    ("ossia", "", "libossia (ossia score's parallel executor)"),
]

# libossia's pool never has fewer than two workers besides the caller.
MIN_THREADS = {"ossia": 3}

# Opt-in (--with-taskflow): a general-purpose task library, not an audio
# engine. Its caller blocks on a future and it misses deadlines here.
TASKFLOW = [
    ("taskflow", "", "Taskflow"),
]

# Opt-in (--with-rack). Rack advances the whole patch one sample at a time and
# is built for tens of heavy modules; on these graphs it misses every deadline
# and takes minutes per cell, so it is not part of the default matrix.
RACK = [
    ("rack", "", "VCV Rack engine model (as shipped: plain worker threads)"),
    ("rack", "rt", "VCV Rack engine model (workers given realtime + workgroup)"),
]

# Rack's cables are one-sample delays, so its audio is the same graph with
# latency: not comparable bit-for-bit with the block engines.
CHECKSUM_EXEMPT = {"rack"}


def run_one(engine, variant, workload, threads, mode, block, blocks, warmup):
    cmd = [BIN, "--engine", engine, "--workload", workload,
           "--threads", str(threads), "--mode", mode, "--block", str(block),
           "--blocks", str(blocks), "--warmup", str(warmup)]
    if variant:
        cmd += ["--variant", variant]
    try:
        out = subprocess.run(cmd, capture_output=True, text=True, timeout=600)
    except subprocess.TimeoutExpired:
        return {"engine": engine, "variant": variant, "workload": workload,
                "threads": threads, "mode": mode, "block": block,
                "error": "timeout"}
    if out.returncode != 0 or not out.stdout.strip():
        return {"engine": engine, "variant": variant, "workload": workload,
                "threads": threads, "mode": mode, "block": block,
                "error": (out.stderr or "no output")[-400:]}
    return json.loads(out.stdout.strip().splitlines()[-1])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--smoke", action="store_true")
    ap.add_argument("--reps", type=int, default=3)
    ap.add_argument("--only", action="append", help="workload(s) to run")
    ap.add_argument("--modes", default="paced,flat")
    ap.add_argument("--threads", default="1,2,4,8")
    ap.add_argument("--block", type=int, default=128)
    ap.add_argument("--blocks", type=int, default=3000,
                    help="measured blocks per run (warm-up is a tenth)")
    ap.add_argument("--name", default=None)
    ap.add_argument("--with-rack", action="store_true",
                    help="also run the (very slow) VCV Rack model")
    ap.add_argument("--with-taskflow", action="store_true",
                    help="also run Taskflow (general-purpose, not realtime)")
    ap.add_argument("--engines", default=None,
                    help="comma list of engines to run (default: all)")
    args = ap.parse_args()

    if not os.path.exists(BIN):
        sys.exit("build first: cmake -S . -B build && cmake --build build -j")

    workloads = args.only or WORKLOADS
    modes = args.modes.split(",")
    threads = [int(t) for t in args.threads.split(",")]
    reps = 1 if args.smoke else args.reps
    if args.smoke:
        threads = [1, 4]

    def blocks_for(mode):
        if args.smoke:
            return (600, 150)
        # Default: 3000 blocks of 128 frames = 8 s of audio per run.
        return (args.blocks, max(64, args.blocks // 10))

    keep = set(args.engines.split(",")) if args.engines else None
    engines = [x for x in ENGINES + (TASKFLOW if args.with_taskflow else [])
               + (RACK if args.with_rack else [])
               if keep is None or x[0] in keep]
    configs = []
    for w in workloads:
        for m in modes:
            configs.append(("serial", "", w, 1, m))
            for (e, v, _) in engines:
                for t in threads:
                    if t >= MIN_THREADS.get(e, 1):
                        configs.append((e, v, w, t, m))

    rows = []
    rng = random.Random(1234)
    total = len(configs) * reps
    done = 0
    for rep in range(reps):
        order = configs[:]
        rng.shuffle(order)
        for (e, v, w, t, m) in order:
            b, wu = blocks_for(m)
            r = run_one(e, v, w, t, m, args.block, b, wu)
            r["rep"] = rep
            rows.append(r)
            done += 1
            if "error" in r:
                print(f"[{done}/{total}] {w:7} {m:5} {e:10} {v:6} t={t} "
                      f"ERROR {r['error']}", flush=True)
            else:
                print(f"[{done}/{total}] {w:7} {m:5} {e:10} {v:6} t={t} "
                      f"p50={r['p50_us']:8.1f} p99={r['p99_us']:8.1f} "
                      f"max={r['max_us']:9.1f} miss={r['misses']:4d} "
                      f"cpu={r['cpu_pct']:6.1f}%", flush=True)

    # Every engine must have rendered the same audio as the serial reference.
    bad = 0
    ref = {}
    for r in rows:
        if r.get("engine") == "serial" and "checksum" in r:
            ref[r["workload"]] = r["checksum"]
    for r in rows:
        if "checksum" not in r or r["workload"] not in ref:
            continue
        if r["engine"] in CHECKSUM_EXEMPT:
            continue
        want = ref[r["workload"]]
        # Exact: every engine runs the same kernels on the same inputs in a
        # fixed per-node order, so the sum is bit-identical. A looser bound
        # once hid a stale-buffer race that moved it in the fifth digit.
        if r["checksum"] != want:
            bad += 1
            print(f"CHECKSUM MISMATCH {r['engine']} {r['variant']} "
                  f"{r['workload']} t={r['threads']}: {r['checksum']} vs {want}")
    print(f"checksum mismatches: {bad}; errors: "
          f"{sum(1 for r in rows if 'error' in r)}")

    cpu = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"],
                         capture_output=True, text=True).stdout.strip()
    meta = {
        "date": datetime.datetime.now().isoformat(timespec="seconds"),
        "cpu": cpu, "os": platform.platform(), "reps": reps,
        "block": args.block, "sample_rate": 48000,
        "engines": [{"engine": e, "variant": v, "label": l}
                    for (e, v, l) in ENGINES],
        "checksum_mismatches": bad,
    }
    os.makedirs(os.path.join(HERE, "results"), exist_ok=True)
    name = args.name or ("smoke" if args.smoke else
                         datetime.date.today().isoformat())
    path = os.path.join(HERE, "results", name + ".json")
    with open(path, "w") as f:
        json.dump({"meta": meta, "rows": rows}, f, indent=1)
    print("wrote", path)


if __name__ == "__main__":
    main()
