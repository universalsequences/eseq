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
| `supernova` | SuperCollider's parallel server: its own `dsp_thread_queue` headers, compiled in | atomic activation counts; a finished node runs its first ready successor itself and pushes the rest onto a lock-free stack. Helpers get one semaphore post per block and busy-wait with a pause back-off inside it |
| `ossia` | libossia (ossia score): its own parallel executor and worker pool headers, compiled in. 3+ threads only | atomic dependency counts; every ready node goes through one shared lock-free queue, and every submit wakes all sleepers. Caller co-runs. Built to replace cpp-taskflow |
| `taskflow` (opt-in, `./run.py --with-taskflow`) | Taskflow, a general work-stealing task-graph executor | per-worker deques with stealing. Not an audio engine: the caller blocks on a future, and it misses deadlines here |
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
- **JACK2, PipeWire, Ardour** — real parallel audio graph executors, but
  their schedulers are not separable from the server or session (Ardour's
  works at whole-route granularity); a comparison would measure IPC or the
  host, not the scheduler.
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
  supernova's, libossia's and Taskflow's helpers are given the same realtime
  policy and joined by hand so they are not handicapped.
- `--threads N` is the total number of threads allowed to run DSP. For
  engines where the caller helps (audiograph, Tracktion, supernova, libossia,
  Rack) that is the caller plus N−1 workers; Taskflow gets N workers because its caller blocks.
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
- supernova and libossia are represented by their scheduler headers, compiled
  unmodified, driving this harness's kernels — not by scsynth or score.
  libossia's node type and thread-setup functions are stand-ins
  (`src/ossia_shim/`, top of `src/engine_ossia.cpp`).
- Output checksums must match the serial reference exactly. An earlier 1e-3
  tolerance hid a stale-buffer race in audiograph (fixed in `5daef0ee3`);
  the `fm` 8-thread audiograph rows in `results/idle*-paced.json` predate
  the fix and their checksums differ in the fifth digit.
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
| `results/REPORT-gap-warm.md`, `gap-warm-paced.json` | All five engines (2026-11-19, 4 repetitions, background load holding the machine in its fast state). Taken BEFORE the precomputed counter reset and the source cursor, so audiograph's `fm` and `chains` rows are slower than the current code |
| `results/REPORT-engines.md`, `engines-paced.json` | First matrix with supernova and libossia, before any of the second round of changes |
| `results/REPORT-idle2.md`, `idle2-paced.json` | Three engines only (2026-11-19, quiet machine, 5 repetitions), after the first round of scheduler changes |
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

A second round, against supernova:

- **Deferred worker check-out** — a block returns when its jobs are done; the
  wait for workers to leave moves to the start of the next block.
- **128-byte cache lines on Apple Silicon** for the ring and shared counters.
- **Two-phase callback wait** — a short spin before the audio thread's first
  park after it last found work.
- **Precomputed pending reset** — per-node start counts are cached with the
  scheduling cache instead of derived from every node record each block.
- **Source cursor** — source nodes are claimed from the source list, not
  pushed through the ready queue. On `fm` at 8 threads: 533 → 403 µs
  (supernova 528) and a quarter less CPU.

Measured and rejected: longer worker spins, a flattened successor table,
per-worker wake semaphores, a LIFO stack in place of the queue.

### The machine has two states

On an otherwise idle Mac, multi-threaded runs of **every** engine are slower
in the tail (slowest 1% about 25% worse) than when something else is running;
one-thread runs are unaffected. The likely cause is cores sleeping between
blocks. Four low-priority `yes > /dev/null` processes pin the fast state.
Comparisons between builds were made that way; say which state a number was
taken in.

Against the best Tracktion pool per cell, paced: the median went from
1.2–1.5× slower on `chains`/`fm` to level or ahead at every thread count but
one (`mixer` at 2 threads: 1.00 and 1.12 in the two passes), and 0.57–0.89 at
8 threads.

## Licensing

Tracktion Engine, JUCE, SuperCollider and VCV Rack are GPLv3 (or commercial);
libossia is LGPLv3.
`src/engine_rack.cpp` is derived from Rack's `Engine.cpp` and the binary links
Tracktion Graph, so this harness is GPLv3 — the same licence as the sequencer
crate. Nothing here is linked into audiograph or the app.
