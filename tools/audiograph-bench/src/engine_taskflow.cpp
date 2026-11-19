// Taskflow: a general-purpose work-stealing task-graph executor. Not designed
// for audio (run().wait() blocks on a future and its workers are ordinary
// threads) but it is the usual answer to "run this DAG in parallel in C++",
// so it marks what a good non-realtime scheduler does with the same graph.
#include "spec.h"

#include <cstdlib>
#include <memory>
#include <os/workgroup.h>
#include <taskflow/taskflow.hpp>

namespace bench {
namespace {

// Taskflow knows nothing about audio workgroups; join its workers by hand so
// it is not handicapped relative to the engines that do.
struct JoinWorkgroup final : tf::WorkerInterface {
  static thread_local os_workgroup_join_token_s token;
  static thread_local bool joined;
  void scheduler_prologue(tf::Worker &) override {
    if (g_workgroup)
      joined = os_workgroup_join((os_workgroup_t)g_workgroup, &token) == 0;
  }
  void scheduler_epilogue(tf::Worker &, std::exception_ptr) override {
    if (joined)
      os_workgroup_leave((os_workgroup_t)g_workgroup, &token);
  }
};
thread_local os_workgroup_join_token_s JoinWorkgroup::token;
thread_local bool JoinWorkgroup::joined = false;

struct Taskflow final : Engine {
  std::vector<NodeState> state;
  std::vector<float *> out;
  std::vector<std::vector<const float *>> in;
  std::unique_ptr<tf::Executor> executor;
  tf::Taskflow flow;
  int sink = 0;
  int frames = 0;
  bool corun = false;

  void build(const Spec &spec, int block, int, int threads,
             const std::string &) override {
    size_t n = spec.nodes.size();
    state.resize(n);
    out.resize(n);
    in.resize(n);
    for (size_t i = 0; i < n; i++) {
      state[i] = spec.nodes[i].init;
      void *p = nullptr;
      posix_memalign(&p, 64, sizeof(float) * (size_t)block);
      memset(p, 0, sizeof(float) * (size_t)block);
      out[i] = (float *)p;
    }
    for (size_t i = 0; i < n; i++)
      for (int src : spec.nodes[i].inputs)
        in[i].push_back(out[(size_t)src]);
    sink = spec.sink();

    // The caller blocks in wait() rather than helping, so give the executor
    // the full thread budget: `threads` workers do DSP, same as the others.
    executor = std::make_unique<tf::Executor>(
        (size_t)threads, std::make_shared<JoinWorkgroup>());
    std::vector<tf::Task> tasks(n);
    for (size_t i = 0; i < n; i++)
      tasks[i] = flow.emplace(
          [this, i] { run_kernel(&state[i], in[i].data(), out[i], frames); });
    for (size_t i = 0; i < n; i++)
      for (int src : spec.nodes[i].inputs)
        tasks[(size_t)src].precede(tasks[i]);
  }

  void process(float *dst, int n) override {
    frames = n;
    executor->run(flow).wait();
    memcpy(dst, out[(size_t)sink], sizeof(float) * (size_t)n);
  }

  void shutdown() override { executor.reset(); }
};

} // namespace

Engine *make_taskflow() { return new Taskflow(); }

} // namespace bench
