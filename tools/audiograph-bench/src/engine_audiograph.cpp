// audiograph: the vendored engine in crates/sequencer/audiograph, built with
// the same -O2 the sequencer crate's build.rs uses.
#include "spec.h"

#include <cstdio>
#include <cstdlib>

extern "C" {
// graph_engine.h is C11 (_Atomic, restrict-free but not C++-clean), so declare
// the handful of entry points the benchmark needs instead of including it.
typedef struct LiveGraph LiveGraph;
typedef void (*KernelFn)(float *const *in, float *const *out, int nframes,
                         void *memory, void *buffers);
typedef void (*InitFn)(void *memory, int sr, int maxBlock,
                       const void *initial_state);
typedef void (*ResetFn)(void *memory);
typedef void (*MigrateFn)(void *newMemory, const void *oldMemory);
// Must mirror NodeVTable in graph_types.h exactly: it is passed by value.
// audiograph_shim.c static-asserts the size.
typedef struct {
  KernelFn process;
  InitFn init;
  ResetFn reset;
  MigrateFn migrate;
  void *begin_event_slice;
  void *schedule_event;
} NodeVTable;

void initialize_engine(int block_size, int sample_rate);
void engine_start_workers(int workers);
void engine_stop_workers(void);
void engine_enable_rt_scheduling(int enable);
void engine_set_os_workgroup(void *oswg);
LiveGraph *create_live_graph(int initial_capacity, int block_size,
                             const char *label, int num_channels);
void destroy_live_graph(LiveGraph *lg);
int apply_add_node(LiveGraph *lg, NodeVTable vtable, size_t state_size,
                   uint64_t logical_id, const char *name, int nInputs,
                   int nOutputs, const void *initial_state);
bool apply_connect(LiveGraph *lg, int src_node, int src_port, int dst_node,
                   int dst_port);
void process_next_block(LiveGraph *lg, float *output_buffer, int nframes);
int bench_audiograph_dac(LiveGraph *lg);
int bench_audiograph_node_count(LiveGraph *lg);
int bench_audiograph_order_count(LiveGraph *lg);
int bench_audiograph_total_jobs(LiveGraph *lg);
void bench_audiograph_profile_tick(void);
void bench_audiograph_profile_report(void);
}

namespace bench {
namespace {

void ag_init(void *memory, int, int, const void *initial_state) {
  memcpy(memory, initial_state, sizeof(NodeState));
}

void ag_process(float *const *in, float *const *out, int n, void *memory,
                void *) {
  run_kernel((NodeState *)memory, (const float *const *)in, out[0], n);
}

struct Audiograph final : Engine {
  LiveGraph *lg = nullptr;
  bool workers = false;

  void build(const Spec &spec, int block, int sr, int threads,
             const std::string &variant) override {
    initialize_engine(block, sr);
    int cap = 64;
    while (cap < (int)spec.nodes.size() * 2 + 16)
      cap *= 2;
    lg = create_live_graph(cap, block, "bench", 1);
    if (!lg) {
      fprintf(stderr, "audiograph: create_live_graph failed\n");
      exit(1);
    }
    NodeVTable vt = {ag_process, ag_init, nullptr, nullptr, nullptr, nullptr};
    std::vector<int> ids(spec.nodes.size());
    for (size_t i = 0; i < spec.nodes.size(); i++) {
      const NodeSpec &n = spec.nodes[i];
      int nin = (int)n.inputs.size();
      ids[i] = apply_add_node(lg, vt, sizeof(NodeState), (uint64_t)(i + 1000),
                              nullptr, nin, 1, &n.init);
      if (ids[i] < 0) {
        fprintf(stderr, "audiograph: add node %zu failed\n", i);
        exit(1);
      }
    }
    for (size_t i = 0; i < spec.nodes.size(); i++) {
      const NodeSpec &n = spec.nodes[i];
      for (size_t p = 0; p < n.inputs.size(); p++) {
        if (!apply_connect(lg, ids[(size_t)n.inputs[p]], 0, ids[i], (int)p)) {
          fprintf(stderr, "audiograph: connect %d -> %zu failed\n",
                  n.inputs[p], i);
          exit(1);
        }
      }
    }
    if (!apply_connect(lg, ids[(size_t)spec.sink()], 0,
                       bench_audiograph_dac(lg), 0)) {
      fprintf(stderr, "audiograph: connect sink -> dac failed\n");
      exit(1);
    }
    if (threads > 1) {
      // "rt" (default) asks for the platform realtime policy on the workers,
      // which is how the sequencer runs it; "nort" leaves them timeshare.
      engine_enable_rt_scheduling(variant == "nort" ? 0 : 1);
      engine_start_workers(threads - 1);
      workers = true;
      if (g_workgroup)
        engine_set_os_workgroup(g_workgroup);
    }
  }

  bool profile = getenv("AGBENCH_PROFILE") != nullptr;
  void process(float *out, int n) override {
    process_next_block(lg, out, n);
    if (profile)
      bench_audiograph_profile_tick();
  }

  void shutdown() override {
    if (profile)
      bench_audiograph_profile_report();
    if (getenv("AGBENCH_DEBUG"))
      fprintf(stderr, "audiograph: serial plan %d of %d jobs\n",
              bench_audiograph_order_count(lg), bench_audiograph_total_jobs(lg));
    if (workers) {
      engine_set_os_workgroup(nullptr);
      engine_stop_workers();
    }
    destroy_live_graph(lg);
  }
};

} // namespace

Engine *make_audiograph() { return new Audiograph(); }

} // namespace bench
