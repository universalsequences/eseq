#!/usr/bin/env python3
"""Turn a graph profile of a real eseq project into a benchmark workload.

eseq built with `--features audio-experiments` can record, for single render
blocks of a playing project, when every node started and finished and which
node feeds which (TINYSEQ_AUDIOGRAPH_PROFILE; see
tools/audio-experiments/README.md). This script picks one recorded block and
writes it as an .agspec file: the same nodes and connections, each node a
stand-in kernel that costs what the real node cost in that block. Node names
are not written.

  ./profile_to_spec.py profile.jsonl --pick median --name project-typical \
      --out specs/project-typical.agspec

The stand-in kernel's cost per step is measured here with the serial engine
(two short single-thread runs), so run it on a quiet machine.
"""
import argparse
import heapq
import json
import os
import re
import statistics
import sys
import tempfile

from run import BIN, run_one


def load_slices(path):
    slices = []
    for line in open(path):
        line = line.strip()
        if not line:
            continue
        d = json.loads(line)
        if d.get("overflow") or not d["nodes"]:
            continue
        slices.append(d)
    return slices


# The profiler's clock ticks in microseconds, so a node that takes a few
# hundred nanoseconds reads as 0 or 1000. Below this, one block's reading says
# little, and the node's average over every recorded block is used instead.
COARSE_NS = 4000


def build(slice_, clock_ns, mean_ns):
    """Return (durations_ns, inputs) in topological order, sink last."""
    dur = {n["id"]: max(0, n["end_ns"] - n["start_ns"] - clock_ns)
           for n in slice_["nodes"]}
    for i, d in dur.items():
        if d < COARSE_NS:
            dur[i] = mean_ns[i]
    ran = set(dur)
    preds = {i: set() for i in ran}
    succs = {i: set() for i in ran}
    for s, d in slice_["edges"]:
        if s in ran and d in ran and s != d:
            preds[d].add(s)
            succs[s].add(d)
    # Kahn's algorithm, lowest id first, so the order is reproducible.
    left = {i: len(preds[i]) for i in ran}
    heap = [i for i in ran if left[i] == 0]
    heapq.heapify(heap)
    order = []
    while heap:
        i = heapq.heappop(heap)
        order.append(i)
        for j in succs[i]:
            left[j] -= 1
            if left[j] == 0:
                heapq.heappush(heap, j)
    if len(order) != len(ran):
        sys.exit("profile graph has a cycle")
    sinks = [i for i in order if not succs[i]]
    # The harness wants one sink as the last node. Move a lone sink to the
    # end; several sinks get a free summing node after them.
    if len(sinks) == 1:
        order.remove(sinks[0])
        order.append(sinks[0])
    index = {i: k for k, i in enumerate(order)}
    durations = [dur[i] for i in order]
    inputs = [sorted(index[p] for p in preds[i]) for i in order]
    if len(sinks) > 1:
        durations.append(0)
        inputs.append(sorted(index[i] for i in sinks))
    return durations, inputs


def write_spec(path, name, steps, inputs):
    with open(path, "w") as f:
        f.write(f"agspec 1 {name} {len(steps)}\n")
        for k, (st, ins) in enumerate(zip(steps, inputs)):
            gain = 1.0 / len(ins) if ins else 1.0
            inc = ((k * 37) % 97 + 1) * 0.0007
            f.write(f"{st} {gain:.9g} {inc:.9g} {len(ins)}"
                    + "".join(f" {i}" for i in ins) + "\n")


def serial_us(spec_path, block):
    r = run_one("serial", "", "spec:" + spec_path, 1, "flat", block, 2000, 200)
    if "error" in r:
        sys.exit("agbench failed: " + r["error"])
    return r["p50_us"]


def critical_path(durations, inputs):
    best = [0.0] * len(durations)
    for k, d in enumerate(durations):
        best[k] = d + max((best[i] for i in inputs[k]), default=0.0)
    return max(best)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("profile")
    ap.add_argument("--pick", default="median", choices=["median", "max", "p90"],
                    help="median | max | p90: which recorded block to replay, "
                         "ranked by total node time")
    ap.add_argument("--name", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.name):
        sys.exit("--name may only contain letters, digits, '.', '_' and '-'")

    if not os.path.exists(BIN):
        sys.exit("build first: cmake -S . -B build && cmake --build build -j")
    slices = load_slices(args.profile)
    if not slices:
        sys.exit("no usable slices in profile")
    # Every node's time includes one pair of clock reads; the cheapest node
    # seen anywhere is a fair estimate of that fixed cost.
    clock_ns = min(n["end_ns"] - n["start_ns"]
                   for s in slices for n in s["nodes"])
    totals = [sum(n["end_ns"] - n["start_ns"] - clock_ns for n in s["nodes"])
              for s in slices]
    ranked = sorted(range(len(slices)), key=lambda i: totals[i])
    pos = {"median": len(ranked) // 2, "max": len(ranked) - 1,
           "p90": int((len(ranked) - 1) * 0.9)}[args.pick]
    chosen = slices[ranked[pos]]
    block = chosen["frames"]
    seen = {}
    for s in slices:
        for n in s["nodes"]:
            seen.setdefault(n["id"], []).append(
                max(0, n["end_ns"] - n["start_ns"] - clock_ns))
    mean_ns = {i: sum(v) / len(v) for i, v in seen.items()}
    durations, inputs = build(chosen, clock_ns, mean_ns)
    target_us = sum(durations) / 1000.0

    # Calibrate the stand-in kernel on this machine: fixed cost per node with
    # no steps, then cost per step.
    with tempfile.TemporaryDirectory() as tmp:
        zero = os.path.join(tmp, "zero.agspec")
        probe = os.path.join(tmp, "probe.agspec")
        write_spec(zero, "zero", [0] * len(durations), inputs)
        base_us = serial_us(zero, block)
        probe_steps = [int(d) for d in durations]  # 1 step per measured ns
        write_spec(probe, "probe", probe_steps, inputs)
        probe_us = serial_us(probe, block)
        ns_per_step = (probe_us - base_us) * 1000.0 / max(1, sum(probe_steps))
        if ns_per_step <= 0:
            sys.exit("calibration failed: the probe run was not slower than "
                     "the empty one (no measurable node time in this block?)")
        fixed_ns = base_us * 1000.0 / len(durations)
        steps = [max(0, round((d - fixed_ns) / ns_per_step)) for d in durations]
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        write_spec(args.out, args.name, steps, inputs)
        got_us = serial_us(args.out, block)

    ds = sorted(durations)
    n = len(ds)
    top = ds[int(n * 0.9):]
    summary = {
        "name": args.name, "pick": args.pick, "block_frames": block,
        "slices_in_profile": len(slices),
        "slice_totals_us": sorted(round(t / 1000.0, 1) for t in totals),
        "workers_when_recorded": chosen.get("workers"),
        "nodes": n, "edges": sum(len(i) for i in inputs),
        "sources": sum(1 for i in inputs if not i),
        "clock_overhead_ns_removed": clock_ns,
        "measured_node_time_us": round(target_us, 1),
        "replayed_serial_us": round(got_us, 1),
        "replay_error_pct": round(100.0 * (got_us - target_us) / target_us, 2),
        "critical_path_us": round(critical_path(durations, inputs) / 1000.0, 1),
        "node_ns_median": statistics.median(ds),
        "node_ns_p90": ds[int((n - 1) * 0.9)],
        "node_ns_max": ds[-1],
        "nodes_under_1us": sum(1 for d in ds if d < 1000),
        "time_us_in_nodes_under_1us": round(sum(d for d in ds if d < 1000) / 1000.0, 1),
        "nodes_over_20us": sum(1 for d in ds if d >= 20000),
        "time_share_heaviest_10pct_nodes": round(sum(top) / max(1, sum(ds)), 3),
        "ns_per_step": round(ns_per_step, 4), "fixed_ns_per_node": round(fixed_ns, 1),
    }
    with open(os.path.splitext(args.out)[0] + ".json", "w") as f:
        json.dump(summary, f, indent=1)
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
