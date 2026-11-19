# audiograph-bench

Compares audiograph's multi-threaded realtime scheduler
(`crates/sequencer/audiograph`) against other open-source engines that execute
an audio graph on several threads.

One binary, `agbench`, builds **the same graph** and runs **the same DSP
kernels** through each engine. The only thing that varies is how nodes are
scheduled across threads and how buffers move between them. Every block
engine's output is checked against a single-threaded reference render.

```sh
./fetch_deps.sh                                   # pinned third-party sources
cmake -S . -B build && cmake --build build -j
./run.py --smoke                                  # ~1 min sanity pass
./run.py --modes paced --reps 2 --name paced      # the headline matrix
./run.py --modes flat  --reps 1 --name flat
./report.py results/paced.json results/flat.json > results/REPORT.md
```

Close anything that does realtime audio (including `metal_seq`) first: another
process's realtime threads compete directly with the ones being measured.

## Engines

| engine | what it is | scheduling model |
|---|---|---|
| `audiograph` | this repo, built with the sequencer crate's `-O2` | per-node atomic pending counts, one bounded lock-free MPMC ready queue, caller helps; workers park on a semaphore |
| `tracktion` | Tracktion Graph's `LockFreeMultiThreadedNodePlayer` (the engine inside Waveform) | the same family: atomic input counters + lock-free MPMC queue + caller helps; additionally runs a node's last successor inline. Six selectable worker-wait strategies |
| `taskflow` | Taskflow, a general work-stealing task-graph executor | per-worker deques with stealing. Not audio-specific: the caller blocks on a future |
| `rack` (opt-in, `./run.py --with-rack`) | VCV Rack v2's engine loop, ported from `src/engine/Engine.cpp` | no DAG scheduling. Whole patch advances one sample at a time; threads race through a shared module index and meet at two spin barriers per sample; a cable is a one-sample delay |
| `serial` | nothing — kernels in topological order on one thread | the floor: pure DSP cost |

Tracktion variants (`--variant`): `semhyb` (`lightweightSemHybrid`, what
Tracktion Engine itself selects), `lwsem`, `rt` (`realTime`, the player's
default constructor), plus `hybrid`, `cv`, `sem`. The report compares
audiograph against whichever Tracktion pool is best **per cell**.

Rack variants: default is faithful to Rack (workers are plain pthreads);
`rt` additionally gives them the realtime policy and audio workgroup the other
engines' helpers get, to separate the model's cost from that omission.

### Looked at and left out

- **JUCE `AudioProcessorGraph`** — single-threaded: it flattens the graph to a
  linear list of render ops run on the audio thread.
- **SuperCollider supernova, JACK2, PipeWire, Ardour** — real parallel audio
  graph executors, but they are servers/applications whose schedulers are not
  separable libraries; a comparison would measure IPC or the host, not the
  scheduler.
- **libossia** — its parallel graph executor is the same counter-plus-pool
  pattern on a private task pool; heavy to build standalone.
- **Faust `-sch`** — compiles one DSP program to a work-stealing task graph.
  It fuses and vectorises the DSP itself, so it cannot run "the same kernels".
- **Rust (`aetherdsp-core`, `knyst`, `fundsp`, `firewheel`, …)** — single
  threaded, or level-parallel on Rayon (a non-realtime pool).

## Workloads

| name | shape | what it stresses |
|---|---|---|
| `mixer` | 64 tracks × (source → 6 effects), 8 per bus, 2 bus effects, master. 474 nodes of ~3.5 µs | a DAW-like session: DSP dominates, so this is about waking and feeding threads |
| `dag` | 20 layers × 50, random fan-in 1–3 with shared outputs. 1001 nodes | irregular readiness order, real fan-out |
| `chains` | 64 chains × 32 one-section filters. 2113 nodes of ~0.5 µs | per-node dispatch cost on serial runs |
| `fm` | 1000 × (2 osc → mul → FM osc) → sum. 4001 nodes | very wide, cheap nodes: queue throughput |

## Method

- **Block 128 frames at 48 kHz** (2.67 ms period), mono.
- **`paced` mode is the headline.** The caller sleeps to each block deadline
  with `mach_wait_until`, exactly like a device callback, so helper threads go
  idle between blocks and each block pays to wake them. That is the cost that
  decides whether audio glitches. `flat` mode runs blocks back to back (an
  offline bounce) and isolates steady-state throughput.
- In paced mode the caller has the Mach time-constraint policy CoreAudio gives
  an IO thread, and creates an **audio workgroup** (`AudioWorkIntervalCreate`)
  that it brackets each block with. audiograph and Tracktion join their
  workers to it through their own public APIs, as they do under a real device;
  Taskflow's workers are joined by hand so it is not handicapped.
- `--threads N` is the total number of threads allowed to run DSP. For
  engines where the caller helps (audiograph, Tracktion, Rack) that is the
  caller plus N−1 workers; Taskflow gets N workers because its caller blocks.
- One process per configuration, order shuffled per repetition.
- 3000 timed blocks after 300 warm-up blocks. p50/p99 are medians across
  repetitions, max is the worst block in any repetition.
- `cpu%` is process CPU time ÷ wall time over the timed window, i.e. what the
  engine costs the machine, including any spinning.

### Caveats worth stating next to any number taken from here

- One machine (Apple M1 Max, 8P+2E), macOS only. audiograph has a Linux path
  (`SCHED_FIFO` / RealtimeKit) that this harness does not exercise.
- Synthetic graphs and kernels. Real sessions have plugins with wildly uneven
  cost; the `mixer` workload is the closest stand-in.
- Tracktion Graph is driven through its public `Node` API with a custom node,
  not through a full Tracktion Engine `Edit`.
- The Rack entry is a port of its engine loop, not Rack. Rack is designed for
  tens of heavyweight per-sample modules; thousands of tiny nodes is far
  outside that regime, and its numbers here say so rather than anything about
  Rack as a product.
- p99 over 3000 blocks rests on 30 samples; treat max as anecdotal.

## Results checked in

All from one Apple M1 Max. Only compare engines **within one file**: the
no-scheduler floor moves 5–10% between sessions.

| file | what |
|---|---|
| `results/REPORT-idle2.md`, `idle2-paced.json` | **Current numbers** (2026-11-19, quiet machine, 5 repetitions), after the scheduler changes below |
| `results/REPORT-idle.md`, `idle-paced.json`, `idle-flat.json` | Same build an hour earlier while Spotlight was indexing (load average 21–28). Agrees in direction; includes the flat-out matrix |
| `results/REPORT-baseline.md`, `baseline-*.json` | Before the scheduler changes (2026-11-18) |
| `results/item{1,3,4}-*.json` | One change at a time, measured on a busy machine; read with `compare.py` |

The scheduler changes measured here, all in `graph_engine.c`:

1. **Inline successor** — a node runs one of the successors it just made ready
   on the same thread instead of pushing it through the ready queue.
3. **Batched completion count** — `jobsInFlight` is decremented once per
   inline chain, not once per node, and the single-thread fallback skips the
   stall watchdog's shared counter.
4. **Serial plan** — when no worker will join a block, the audio thread runs a
   precomputed depth-first order with no queue and no atomics.

(Item 2, per-worker queues with stealing, and item 5, choosing the worker
count from measured cost, were not done.)

Against the best Tracktion pool per cell, paced: the median went from
1.2–1.5× slower on `chains`/`fm` to level or ahead at every thread count but
one (`mixer` at 2 threads: 1.00 and 1.12 in the two passes), and 0.57–0.89 at
8 threads.

## Licensing

Tracktion Engine, JUCE and VCV Rack are GPLv3 (or commercial).
`src/engine_rack.cpp` is derived from Rack's `Engine.cpp` and the binary links
Tracktion Graph, so this harness is GPLv3 — the same licence as the sequencer
crate. Nothing here is linked into audiograph or the app.
