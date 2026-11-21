// Worker count from measured work: a graph with many nodes but little real
// work wakes few workers, heavy parallel work wakes all the graph's shape
// allows, and the count does not fall back the moment the work does.
#include "../graph_edit.h"
#include "../graph_engine.h"
#include "../graph_nodes.h"
#include <assert.h>
#include <math.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#define BLOCK_SIZE 512
#define WORKERS 4
#define CHEAP_TRACKS 120
#define HEAVY_CHAINS 32
#define HEAVY_LENGTH 8

// Passes its input through after burning tens of microseconds.
static void burn_process(float *const *in, float *const *out, int nframes,
                         void *state, void *buffers) {
  (void)state;
  (void)buffers;
  volatile float sink = 0.0f;
  for (int i = 0; i < 40000; i++)
    sink = sink * 0.999f + (float)i;
  for (int i = 0; i < nframes; i++)
    out[0][i] = in[0][i];
}

static const NodeVTable BURN_VTABLE = {.process = burn_process};

static void timeout_handler(int sig) {
  (void)sig;
  fprintf(stderr, "worker count test timed out\n");
  exit(2);
}

static void render(LiveGraph *lg, int blocks, float expected) {
  float output[BLOCK_SIZE];
  for (int b = 0; b < blocks; b++) {
    process_next_block(lg, output, BLOCK_SIZE);
    for (int i = 0; i < BLOCK_SIZE; i++) {
      if (fabsf(output[i] - expected) > 0.01f) {
        fprintf(stderr, "block %d frame %d: got %f, expected %f\n", b, i,
                output[i], expected);
        exit(1);
      }
    }
  }
}

// Workers the last block asked for (a block that ran long raises it).
static int workers_woken(void) {
  return atomic_load_explicit(&g_engine.activeWorkerLimit, memory_order_acquire);
}

// Renders until a block asks for `want` workers; fails after `limit` blocks.
// One block is not enough to judge by: costs take a few blocks to measure,
// and a block the OS preempted wakes every worker for a while afterwards.
static void render_until_workers(LiveGraph *lg, bool (*ok)(int), int limit,
                                 float expected, const char *what) {
  for (int b = 0; b < limit; b++) {
    render(lg, 1, expected);
    if (ok(workers_woken()))
      return;
  }
  fprintf(stderr, "%s: still %d workers after %d blocks\n", what,
          workers_woken(), limit);
  exit(1);
}

static bool fewer_than_all(int workers) { return workers < WORKERS; }
static bool all(int workers) { return workers == WORKERS; }

int main(void) {
  signal(SIGALRM, timeout_handler);
  alarm(60);

  initialize_engine(BLOCK_SIZE, 48000);
  engine_start_workers(WORKERS);

  LiveGraph *lg = create_live_graph(64, BLOCK_SIZE, "worker_count", 1);
  assert(lg != NULL);

  // Hundreds of nodes, almost no work: one short heavy chain among gains.
  for (int t = 0; t < CHEAP_TRACKS; t++) {
    int src = live_add_number(lg, 1.0f, "src");
    int gain = live_add_gain(lg, 1.0f, "gain");
    assert(src >= 0 && gain >= 0);
    assert(graph_connect(lg, src, 0, gain, 0));
    assert(graph_connect(lg, gain, 0, lg->dac_node_id, 0));
  }
  int light_src = live_add_number(lg, 1.0f, "light_src");
  int light = add_node(lg, BURN_VTABLE, sizeof(float), "burn", 1, 1, NULL, 0);
  assert(light_src >= 0 && light >= 0);
  assert(graph_connect(lg, light_src, 0, light, 0));
  assert(graph_connect(lg, light, 0, lg->dac_node_id, 0));

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  // No serial plan in diagnostics builds, so no costs: audio only.
  render(lg, 50, CHEAP_TRACKS + 1.0f);
  printf("diagnostics build: worker count checks skipped\n");
#else
  render_until_workers(lg, fewer_than_all, 400, CHEAP_TRACKS + 1.0f,
                       "light graph");
  printf("light graph: %d of %d workers\n", workers_woken(), WORKERS);

  // The host says the load is about to change: everyone, at once, and back
  // to the measured count when nothing came of it.
  live_expect_load_change(lg);
  render(lg, 1, CHEAP_TRACKS + 1.0f);
  assert(workers_woken() == WORKERS);
  render_until_workers(lg, fewer_than_all, 400, CHEAP_TRACKS + 1.0f,
                       "light graph after a load-change hint");
  printf("load-change hint: all %d workers, then %d\n", WORKERS, workers_woken());

  // Heavy work in parallel chains: every worker the shape allows.
  int heavy_src[HEAVY_CHAINS], heavy[HEAVY_CHAINS][HEAVY_LENGTH];
  for (int c = 0; c < HEAVY_CHAINS; c++) {
    heavy_src[c] = live_add_number(lg, 1.0f, "heavy_src");
    assert(heavy_src[c] >= 0);
    int prev = heavy_src[c];
    for (int i = 0; i < HEAVY_LENGTH; i++) {
      heavy[c][i] = add_node(lg, BURN_VTABLE, sizeof(float), "burn", 1, 1, NULL, 0);
      assert(heavy[c][i] >= 0);
      assert(graph_connect(lg, prev, 0, heavy[c][i], 0));
      prev = heavy[c][i];
    }
    assert(graph_connect(lg, prev, 0, lg->dac_node_id, 0));
  }
  const float with_heavy = CHEAP_TRACKS + 1.0f + HEAVY_CHAINS;
  render_until_workers(lg, all, 400, with_heavy, "heavy graph");
  // Let any "ran long" hold lapse so the count below comes from the costs.
  render(lg, 40, with_heavy);
  assert(workers_woken() == WORKERS);
  printf("heavy graph: %d of %d workers\n", workers_woken(), WORKERS);

  // The work goes away; the count must not follow it at once.
  for (int c = 0; c < HEAVY_CHAINS; c++) {
    for (int i = 0; i < HEAVY_LENGTH; i++)
      assert(delete_node(lg, heavy[c][i]));
    assert(delete_node(lg, heavy_src[c]));
  }
  render(lg, 40, CHEAP_TRACKS + 1.0f);
  assert(workers_woken() == WORKERS);
  printf("after the heavy work stops: still %d workers\n", workers_woken());
#endif

  destroy_live_graph(lg);
  engine_stop_workers();
  alarm(0);
  printf("worker count test passed\n");
  return 0;
}
