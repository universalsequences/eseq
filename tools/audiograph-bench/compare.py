#!/usr/bin/env python3
"""Compare audiograph across result sets, against the best Tracktion pool.

  ./compare.py baseline=results/baseline-paced.json item1=results/item1-paced.json

The first set is the baseline and supplies the Tracktion numbers. Cells show
audiograph p50 / p99 (µs, median across reps); "vsT" is audiograph p50 divided
by the best Tracktion pool's p50 for that cell (below 1.00 = audiograph wins).
"""
import json
import statistics
import sys
from collections import defaultdict


def load(path):
    cells = defaultdict(list)
    for r in json.load(open(path))["rows"]:
        if "error" not in r:
            cells[(r["mode"], r["workload"], r["engine"], r["variant"],
                   r["threads"])].append(r)
    return {k: {"p50": statistics.median(x["p50_us"] for x in v),
                "p99": statistics.median(x["p99_us"] for x in v),
                "max": max(x["max_us"] for x in v),
                "cpu": statistics.median(x["cpu_pct"] for x in v)}
            for k, v in cells.items()}


sets = [(a.split("=")[0], load(a.split("=")[1])) for a in sys.argv[1:]]
base = sets[0][1]
modes = sorted({k[0] for k in base}, reverse=True)
for mode in modes:
    print(f"\n### {mode}\n")
    head = "| workload | thr | floor | Tracktion best p50/p99 |"
    for name, _ in sets:
        head += f" {name} p50/p99 (cpu) | vsT |"
    print(head)
    print("|---|---:|---:|---:|" + "---:|---:|" * len(sets))
    for w in ("mixer", "dag", "chains", "fm"):
        for t in (1, 2, 4, 8):
            tr = [base.get((mode, w, "tracktion", v, t))
                  for v in ("semhyb", "lwsem", "rt")]
            tr = [x for x in tr if x]
            if not tr:
                continue
            tp50 = min(x["p50"] for x in tr)
            tp99 = min(x["p99"] for x in tr)
            fl = base.get((mode, w, "serial", "", 1))
            line = (f"| {w} | {t} | {fl['p50']:.0f} | "
                    f"{tp50:.0f} / {tp99:.0f} |")
            for _, s in sets:
                a = s.get((mode, w, "audiograph", "", t))
                if not a:
                    line += " | |"
                    continue
                line += (f" {a['p50']:.0f} / {a['p99']:.0f} ({a['cpu']:.0f}%) |"
                         f" {a['p50'] / tp50:.2f} |")
            print(line)
