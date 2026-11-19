// LiveGraph is a C11 struct with _Atomic members, so the C++ adapter reaches
// the two fields it needs through this C shim.
#include "graph_engine.h"

// The C++ adapter redeclares NodeVTable as six pointers; fail the build if the
// real one ever grows.
_Static_assert(sizeof(NodeVTable) == 6 * sizeof(void *),
               "update NodeVTable mirror in engine_audiograph.cpp");

int bench_audiograph_dac(LiveGraph *lg) { return lg->dac_node_id; }
int bench_audiograph_node_count(LiveGraph *lg) { return lg->node_count; }
int bench_audiograph_order_count(LiveGraph *lg) { return lg->sched.order_count; }
int bench_audiograph_total_jobs(LiveGraph *lg) { return lg->sched.cached_total_jobs; }

// --- Where a block's time goes (AGBENCH_PROFILE=1) --------------------------
// Uses audiograph's own capture (AUDIOGRAPH_EXPERIMENTS builds): one block in
// every 16 records each node's start/end and executing slot, and when each
// worker joined. Summarised as averages over the captured blocks.
#ifdef AUDIOGRAPH_EXPERIMENTS
#include "graph_profile.h"
#include <stdio.h>
#include <stdlib.h>

static GraphProfile *prof;
static int prof_tick, prof_blocks;
static double acc_dur, acc_head, acc_tail, acc_busy, acc_span, acc_gap;
static double acc_join[GRAPH_PROFILE_SLOTS], acc_first[GRAPH_PROFILE_SLOTS];
static int n_join[GRAPH_PROFILE_SLOTS];
static double acc_runs, acc_slots;
// Helper start times ordered within each block: k-th helper to run a node.
static double acc_rank[GRAPH_PROFILE_SLOTS];
static int n_rank[GRAPH_PROFILE_SLOTS];

static int by_double(const void *a, const void *b) {
  double x = *(const double *)a, y = *(const double *)b;
  return x < y ? -1 : x > y;
}

static int by_start(const void *a, const void *b) {
  const GraphProfileNode *x = a, *y = b;
  if (x->worker != y->worker)
    return x->worker - y->worker;
  return x->start_ns < y->start_ns ? -1 : x->start_ns > y->start_ns;
}

void bench_audiograph_profile_tick(void) {
  if (!prof)
    prof = malloc(sizeof(*prof));
  if (graph_profile_take(prof) && !prof->overflow) {
    GraphProfile *p = prof;
    double dur = (double)(p->end_ns - p->start_ns);
    uint64_t first_any = UINT64_MAX, last_any = 0;
    static GraphProfileNode sorted[GRAPH_PROFILE_NODES];
    int n = 0;
    for (int i = 0; i < p->node_count; i++)
      if (p->nodes[i].start_ns)
        sorted[n++] = p->nodes[i];
    qsort(sorted, (size_t)n, sizeof(sorted[0]), by_start);
    double busy = 0, span = 0, gap = 0;
    int slots = 0, runs = 0;
    double starts[GRAPH_PROFILE_SLOTS];
    int n_starts = 0;
    for (int i = 0; i < n;) {
      int w = sorted[i].worker, j = i;
      uint64_t first = sorted[i].start_ns, last = 0, prev_end = 0;
      for (; j < n && sorted[j].worker == w; j++) {
        busy += (double)(sorted[j].end_ns - sorted[j].start_ns);
        // A pause between two nodes on one thread longer than 2 us is time
        // spent looking for work or asleep, not per-node overhead.
        if (prev_end && sorted[j].start_ns > prev_end + 2000) {
          gap += (double)(sorted[j].start_ns - prev_end);
          runs++;
        }
        prev_end = sorted[j].end_ns;
        if (sorted[j].end_ns > last)
          last = sorted[j].end_ns;
      }
      span += (double)(last - first);
      if (first < first_any) first_any = first;
      if (last > last_any) last_any = last;
      if (w > 0 && w < GRAPH_PROFILE_SLOTS)
        starts[n_starts++] = (double)(first - p->start_ns);
      if (w >= 0 && w < GRAPH_PROFILE_SLOTS) {
        acc_first[w] += (double)(first - p->start_ns);
        if (p->worker_join_ns[w] > p->start_ns) {
          acc_join[w] += (double)(p->worker_join_ns[w] - p->start_ns);
        }
        n_join[w]++;
      }
      slots++;
      i = j;
    }
    if (n > 0) {
      qsort(starts, (size_t)n_starts, sizeof(double), by_double);
      for (int k = 0; k < n_starts; k++) {
        acc_rank[k] += starts[k];
        n_rank[k]++;
      }
      acc_dur += dur;
      acc_head += (double)(first_any - p->start_ns);
      acc_tail += (double)(p->end_ns - last_any);
      acc_busy += busy;
      acc_span += span;
      acc_gap += gap;
      acc_runs += runs;
      acc_slots += slots;
      prof_blocks++;
    }
  }
  if ((prof_tick++ & 15) == 0)
    (void)graph_profile_request();
}

void bench_audiograph_profile_report(void) {
  if (!prof_blocks)
    return;
  double b = prof_blocks, us = 1e-3;
  fprintf(stderr,
          "profile: %d blocks | block %.0f us | before first node %.1f us | "
          "after last node %.1f us | threads used %.1f\n",
          prof_blocks, acc_dur / b * us, acc_head / b * us, acc_tail / b * us,
          acc_slots / b);
  fprintf(stderr,
          "profile: in kernels %.0f us (summed) | thread spans %.0f us | "
          "of spans: pauses >2us %.0f us in %.1f pauses, short overhead %.0f us\n",
          acc_busy / b * us, acc_span / b * us, acc_gap / b * us, acc_runs / b,
          (acc_span - acc_busy - acc_gap) / b * us);
  fprintf(stderr, "profile: per slot, first node at (us):");
  for (int s = 0; s < GRAPH_PROFILE_SLOTS; s++)
    if (n_join[s])
      fprintf(stderr, " s%d=%.0f(joined %.0f, ran in %.0f%%)", s,
              acc_first[s] / n_join[s] * us, acc_join[s] / n_join[s] * us,
              100.0 * n_join[s] / b);
  fprintf(stderr, "\nprofile: helpers' first node, in the order they started (us):");
  for (int k = 0; k < GRAPH_PROFILE_SLOTS; k++)
    if (n_rank[k])
      fprintf(stderr, " %.0f", acc_rank[k] / n_rank[k] * us);
  fprintf(stderr, "\n");
}
#else
void bench_audiograph_profile_tick(void) {}
void bench_audiograph_profile_report(void) {}
#endif
