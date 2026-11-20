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
  cost; see "Replaying a real project" for recorded ones.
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
| `results/REPORT-eseq-warm.md`, `eseq-warm-paced.json` | **Real-project replay** (2026-11-20, 4 repetitions of 1000 blocks of 512 frames, fast state). See "Replaying a real project" below |
| `results/REPORT-eseq-idle.md`, `REPORT-eseq-idle2.md`, `eseq-idle*-paced.json` | The same replay on the machine left alone, twice. The first pass overlapped a Time Machine backup |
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

## Replaying a real project

The four workloads above are synthetic. `specs/*.agspec` are recordings of two
real eseq projects, replayed: the same nodes and connections the app rendered,
each node replaced by a stand-in kernel that costs what the real node cost.

| spec | nodes | connections | sources | one-thread cost | longest dependency chain |
|---|---|---|---|---|---|
| `eseq-17trk-typical` | 1,878 | 3,117 | 268 | 6,959 µs | 2,527 µs |
| `eseq-17trk-busiest` | 1,878 | 3,117 | 268 | 7,685 µs | 2,859 µs |
| `eseq-19trk-typical` | 2,774 | 4,570 | 413 | 13,240 µs | 1,766 µs |
| `eseq-19trk-busiest` | 2,774 | 4,570 | 413 | 13,822 µs | 1,766 µs |

They look nothing like the synthetic graphs. The median node costs 100–150 ns,
over 90% of nodes cost under 1 µs and together account for about 0.3 ms, and
around 50 nodes over 20 µs carry most of the block. The longest dependency
chain is a floor no scheduler can go under, and on the 17-track project it is
already 36% of the one-thread cost.

How a spec is made:

1. Build eseq's `audio_experiment` with `--features audio-experiments` and run
   a project through the real device callback with
   `TINYSEQ_AUDIOGRAPH_PROFILE=out.jsonl` set; `touch out.jsonl.request` while
   it plays records 40 single blocks, one every half second, with every
   node's start and end time and the edge list (`graph_profile.c`).
2. `./profile_to_spec.py out.jsonl --pick median --name NAME --out specs/NAME.agspec`
   picks the median (`typical`) or most expensive (`busiest`) recorded block,
   calibrates the stand-in kernel against the serial engine on this machine,
   and writes the spec with a `.json` summary beside it. Node names are not
   written.
3. `./run.py --only spec:specs/NAME.agspec --block 512 --blocks 1000 --modes paced --threads 4,5,8`

eseq renders 512-frame blocks at 48 kHz (a 10,667 µs deadline) on 4 workers
plus the callback, so 5 threads is the configuration the app runs.

### What it shows (fast state, p50 / p99 / worst block in µs, CPU)

| | 19-track, 5 threads | 19-track, 8 threads | 17-track, 5 threads | 17-track, 8 threads |
|---|---|---|---|---|
| audiograph | 3615 / 3672 / 4330, 143% | 2704 / 2743 / 2897, 151% | 3435 / 3478 / 3508, 81% | 3153 / 3187 / 3258, 91% |
| Tracktion (best pool) | 3680 / 3809 / 4402 | 2977 / 3097 / 3303 | 3555 / 3660 / 3819 | 3350 / 3418 / 3496 |
| supernova | 4042 / 4202 / 4240, 188% | 3090 / 3189 / 3235, 230% | 3153 / 3312 / 3881, 148% | 3007 / 3058 / 3092, 222% |
| libossia | 3745 / 4161 / 4331 | 2895 / 3142 / 3490, 163% | 3495 / 3716 / 3830 | 3266 / 3424 / 3487 |

(`typical` specs; the `busiest` ones rank the same way, except that Tracktion
and audiograph tie on the 19-track one at 4 threads.)

- The engines sit within about 15% of each other. A few heavy nodes and the
  dependency chain decide the block time, and the scheduler has little left
  to win. The large gaps on the synthetic `fm` and `chains` graphs do not
  carry over.
- On the larger project audiograph is fastest at every thread count, by 7–14%
  at 8 threads, with the lowest CPU.
- On the smaller project supernova is 5–9% faster and uses 1.7–2.4× the CPU.
  Its helpers spin through the block. audiograph's park when the queue is
  empty, which probably makes them late to the next heavy node; that has not
  been measured. audiograph is ahead of Tracktion
  and libossia there.
- The harness at 5 threads (3,435 and 3,615 µs) lands within 6% of the
  callback medians eseq itself reported while the profiles were recorded
  (about 3,255 and 3,430 µs).

### On the machine left alone

The two idle passes are noisier for every engine and rank differently:

- Medians: on the 19-track project audiograph and Tracktion's semaphore pools
  are level at 4 and 5 threads; on the 17-track project Tracktion's hybrid
  pool is about 10% ahead at 4 threads (3,636 against 4,076 µs). At 8 threads
  on the 19-track project libossia (3,311 µs) and supernova (3,509 µs) are
  ahead of audiograph (4,089 µs), the reverse of the fast state.
- Deadlines, out of 48,000 blocks per engine per pass: Tracktion's semaphore
  pools missed none in either pass and have the tightest worst blocks (6.2
  and 5.1 ms). audiograph missed 1 in the first pass and none in the second
  (worst blocks 13.9 and 9.6 ms). libossia missed 12 and 5. supernova missed
  565 and 163, mostly on the 17-track project.

The first pass overlapped a Time Machine backup |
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

## Replaying a real project

The four workloads above are synthetic. `specs/*.agspec` are recordings of two
real eseq projects, replayed: the same nodes and connections the app rendered,
each node replaced by a stand-in kernel that costs what the real node cost.

| spec | nodes | connections | sources | one-thread cost | longest dependency chain |
|---|---|---|---|---|---|
| `eseq-17trk-typical` | 1,878 | 3,117 | 268 | 6,959 µs | 2,527 µs |
| `eseq-17trk-busiest` | 1,878 | 3,117 | 268 | 7,685 µs | 2,859 µs |
| `eseq-19trk-typical` | 2,774 | 4,570 | 413 | 13,240 µs | 1,766 µs |
| `eseq-19trk-busiest` | 2,774 | 4,570 | 413 | 13,822 µs | 1,766 µs |

They look nothing like the synthetic graphs. The median node costs 100–150 ns,
over 90% of nodes cost under 1 µs and together account for about 0.3 ms, and
around 50 nodes over 20 µs carry most of the block. The longest dependency
chain is a floor no scheduler can go under, and on the 17-track project it is
already 36% of the one-thread cost.

How a spec is made:

1. Build eseq's `audio_experiment` with `--features audio-experiments` and run
   a project through the real device callback with
   `TINYSEQ_AUDIOGRAPH_PROFILE=out.jsonl` set; `touch out.jsonl.request` while
   it plays records 40 single blocks, one every half second, with every
   node's start and end time and the edge list (`graph_profile.c`).
2. `./profile_to_spec.py out.jsonl --pick median --name NAME --out specs/NAME.agspec`
   picks the median (`typical`) or most expensive (`busiest`) recorded block,
   calibrates the stand-in kernel against the serial engine on this machine,
   and writes the spec with a `.json` summary beside it. Node names are not
   written.
3. `./run.py --only spec:specs/NAME.agspec --block 512 --blocks 1000 --modes paced --threads 4,5,8`

eseq renders 512-frame blocks at 48 kHz (a 10,667 µs deadline) on 4 workers
plus the callback, so 5 threads is the configuration the app runs.

### What it shows (fast state, p50 / p99 / worst block in µs, CPU)

| | 19-track, 5 threads | 19-track, 8 threads | 17-track, 5 threads | 17-track, 8 threads |
|---|---|---|---|---|
| audiograph | 3615 / 3672 / 4330, 143% | 2704 / 2743 / 2897, 151% | 3435 / 3478 / 3508, 81% | 3153 / 3187 / 3258, 91% |
| Tracktion (best pool) | 3680 / 3809 / 4402 | 2977 / 3097 / 3303 | 3555 / 3660 / 3819 | 3350 / 3418 / 3496 |
| supernova | 4042 / 4202 / 4240, 188% | 3090 / 3189 / 3235, 230% | 3153 / 3312 / 3881, 148% | 3007 / 3058 / 3092, 222% |
| libossia | 3745 / 4161 / 4331 | 2895 / 3142 / 3490, 163% | 3495 / 3716 / 3830 | 3266 / 3424 / 3487 |

(`typical` specs; the `busiest` ones rank the same way, except that Tracktion
and audiograph tie on the 19-track one at 4 threads.)

- The engines sit within about 15% of each other. A few heavy nodes and the
  dependency chain decide the block time, and the scheduler has little left
  to win. The large gaps on the synthetic `fm` and `chains` graphs do not
  carry over.
- On the larger project audiograph is fastest at every thread count, by 7–14%
  at 8 threads, with the lowest CPU.
- On the smaller project supernova is 5–9% faster and uses 1.7–2.4× the CPU.
  Its helpers spin through the block. audiograph's park when the queue is
  empty, which probably makes them late to the next heavy node; that has not
  been measured. audiograph is ahead of Tracktion
  and libossia there.
- The harness at 5 threads (3,435 and 3,615 µs) lands within 6% of the
  callback medians eseq itself reported while the profiles were recorded
  (about 3,255 and 3,430 µs).

### On the machine left alone

The two idle passes are noisier for every engine and rank differently:

- Medians: audiograph and Tracktion's semaphore pools are level at 4 and 5
  threads. At 8 threads on the 19-track project libossia (3,311 µs) and
  supernova (3,509 µs) are ahead of audiograph (4,089 µs), the reverse of the
  fast state.
- Deadlines: Tracktion's semaphore pools missed none in either pass and have
  the tightest worst cases (under 5.1 ms). audiograph missed 1 block in the
  first pass and none in the second, with worst blocks of 5–9.6 ms. libossia
  missed 12 and 5. supernova missed several hundred in the first pass and 163
  in the second, almost all on the 17-track project.

The first pass overlapped a Time Machine backup and the app itself was open
during both, so treat single worst blocks as anecdotes; the supernova misses
and Tracktion's clean tail did reproduce.

### Limits of the replay

- Stand-ins are mono with one output. The real nodes move stereo buffers and
  touch their own state, so cache behaviour is not reproduced.
- Every block replays the same recorded block. A real project's cost moves
  from block to block.
- The profiler's clock ticks in microseconds. Nodes that read under 4 µs use
  their average over all 40 recorded blocks. Replayed one-thread cost is
  within 1.6–2.2% of the measured total.
- The one-thread engine cannot make the 19-track deadline (13.2 ms of work in
  10.7 ms), so its paced rows for that project are meaningless; use the
  one-thread cost in the table above.

## Licensing

Tracktion Engine, JUCE, SuperCollider and VCV Rack are GPLv3 (or commercial);
libossia is LGPLv3.
`src/engine_rack.cpp` is derived from Rack's `Engine.cpp` and the binary links
Tracktion Graph, so this harness is GPLv3 — the same licence as the sequencer
crate. Nothing here is linked into audiograph or the app.
