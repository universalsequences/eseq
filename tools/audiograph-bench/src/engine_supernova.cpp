// supernova: SuperCollider's parallel server. This adapter compiles
// supernova's own scheduler headers (server/supernova/dsp_thread_queue/) and
// drives them with the harness's kernels; none of scsynth's node tree, unit
// generators or OSC layer is involved.
//
// The model, in supernova's words: every queue item carries an atomic
// activation count (its number of predecessors) and a successor list. A
// finished item decrements its successors; the first one that reaches zero is
// run directly by the same thread, the rest go onto a lock-free stack. The
// audio thread wakes the helpers with one semaphore post each at the start of
// a tick, takes part itself, and then busy-waits (pause instruction with
// exponential back-off) until the tick's node count reaches zero. Helpers go
// back to their semaphore between ticks.
//
// What is not supernova's: helper threads get the Mach time-constraint policy
// and join the run's audio workgroup through the pool's thread_init hook, the
// same treatment the other engines' helpers get here. supernova itself gives
// its helpers a realtime priority through that hook.
#include "spec.h"

#include <cstdlib>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <algorithm>
#include <atomic>
#include <memory>
#include <os/workgroup.h>
#include <pthread.h>

// supernova's headers assert freely and expect these from its build.
#ifndef NDEBUG
#define NDEBUG
#endif
#include "dsp_thread_queue/dsp_thread.hpp"

namespace bench {
namespace {

struct Supernova;

struct Job {
  Supernova *engine;
  uint32_t node;
  inline void operator()(unsigned thread_index);
};

struct HelperInit {
  double periodNs = 0;
  HelperInit() = default;
  explicit HelperInit(double period) : periodNs(period) {}
  void operator()(int) {
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    auto abs = [&](double ns) { return (uint32_t)(ns * tb.denom / tb.numer); };
    thread_time_constraint_policy_data_t pol;
    pol.period = abs(periodNs);
    pol.computation = abs(periodNs * 0.5);
    pol.constraint = abs(periodNs);
    pol.preemptible = 1;
    thread_policy_set(pthread_mach_thread_np(pthread_self()),
                      THREAD_TIME_CONSTRAINT_POLICY, (thread_policy_t)&pol,
                      THREAD_TIME_CONSTRAINT_POLICY_COUNT);
    // The hook only runs at thread start, and a thread must leave its
    // workgroup before it exits (the OS traps otherwise), so the leave hangs
    // off a thread_local's destructor.
    struct Membership {
      os_workgroup_join_token_s token;
      bool joined = false;
      ~Membership() {
        if (joined)
          os_workgroup_leave((os_workgroup_t)g_workgroup, &token);
      }
    };
    static thread_local Membership membership;
    if (g_workgroup)
      membership.joined =
          os_workgroup_join((os_workgroup_t)g_workgroup, &membership.token) == 0;
  }
};

using Queue = nova::dsp_thread_queue<Job>;
using Item = nova::dsp_thread_queue_item<Job>;
using Pool = nova::dsp_thread_pool<Job, HelperInit>;

struct Supernova final : Engine {
  std::vector<NodeState> state;
  std::vector<float *> out;
  std::vector<std::vector<const float *>> in;
  std::unique_ptr<Pool> pool;
  int sink = 0;
  int frames = 0;

  // AGBENCH_PROFILE=1: when, within a block, each thread ran its first node.
  bool profile = getenv("AGBENCH_PROFILE") != nullptr;
  struct alignas(64) First {
    uint64_t at = 0, last = 0, busy = 0;
  };
  double accBusy = 0, accSpan = 0, accTail = 0, accMain = 0;
  First first[64];
  uint64_t tickStart = 0;
  double accRank[64] = {};
  double accEnd = 0, accLast = 0;
  int ticks = 0, nThreads = 1;
  std::atomic<uint64_t> lastEnd{0};

  void build(const Spec &spec, int block, int sr, int threads,
             const std::string &) override {
    nThreads = threads;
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
    std::vector<std::vector<uint32_t>> succ(n);
    for (size_t i = 0; i < n; i++)
      for (int src : spec.nodes[i].inputs) {
        in[i].push_back(out[(size_t)src]);
        succ[(size_t)src].push_back((uint32_t)i);
      }
    sink = spec.sink();

    // An item is constructed with pointers to its successors, so allocate
    // back to front: spec nodes are in topological order.
    auto queue = std::make_unique<Queue>(n);
    std::vector<Item *> items(n, nullptr);
    for (size_t k = n; k-- > 0;) {
      Item::successor_list list((uint32_t)succ[k].size());
      for (size_t s = 0; s < succ[k].size(); s++)
        list[s] = items[succ[k][s]];
      auto limit = (Item::activation_limit_t)spec.nodes[k].inputs.size();
      items[k] = queue->allocate_queue_item(Job{this, (uint32_t)k}, list, limit);
      if (limit == 0)
        queue->add_initially_runnable(items[k]);
    }

    double periodNs = 1e9 * (double)block / (double)sr;
    pool = std::make_unique<Pool>((Pool::thread_count_t)threads, false,
                                  HelperInit(periodNs));
    pool->reset_queue(std::move(queue));
    try {
      pool->start_threads();
    } catch (const std::exception &e) {
      fprintf(stderr, "supernova: start_threads: %s\n", e.what());
      exit(2);
    }
  }

  void process(float *dst, int n) override {
    frames = n;
    if (profile) {
      for (int t = 0; t < nThreads; t++)
        first[t] = First{};
      tickStart = mach_absolute_time();
    }
    pool->run();
    if (profile) {
      uint64_t end = mach_absolute_time();
      double starts[64];
      int k = 0;
      for (int t = 1; t < nThreads; t++)
        if (first[t].at)
          starts[k++] = (double)(first[t].at - tickStart);
      std::sort(starts, starts + k);
      for (int i = 0; i < k; i++)
        accRank[i] += starts[i];
      accEnd += (double)(end - tickStart);
      if (k == nThreads - 1) {
        ticks++;
        uint64_t lastAny = 0;
        for (int t = 0; t < nThreads; t++) {
          accBusy += (double)first[t].busy;
          accSpan += (double)(first[t].last - first[t].at);
          lastAny = std::max(lastAny, first[t].last);
        }
        accTail += (double)(end - lastAny);
        accMain += (double)(first[0].at - tickStart);
      }
      else
        for (int i = 0; i < k; i++)
          accRank[i] -= starts[i];
    }
    memcpy(dst, out[(size_t)sink], sizeof(float) * (size_t)n);
  }

  void shutdown() override {
    if (pool)
      pool->terminate_threads();
    if (profile && ticks) {
      mach_timebase_info_data_t tb;
      mach_timebase_info(&tb);
      double us = (double)tb.numer / (double)tb.denom / 1000.0;
      fprintf(stderr, "profile: %d blocks with every helper | helpers' first "
                      "node, in the order they started (us):", ticks);
      for (int i = 0; i < nThreads - 1; i++)
        fprintf(stderr, " %.0f", accRank[i] / ticks * us);
      fprintf(stderr, "\n");
      fprintf(stderr, "profile: block %.0f us | before first node %.1f us | "
                      "after last node %.1f us | in kernels %.0f us (summed) | "
                      "thread spans %.0f us\n",
              accEnd / (ticks ? ticks : 1) * us, accMain / ticks * us,
              accTail / ticks * us, accBusy / ticks * us, accSpan / ticks * us);
    }
  }
};

inline void Job::operator()(unsigned thread_index) {
  Supernova *e = engine;
  if (e->profile && thread_index < 64) {
    uint64_t t0 = mach_absolute_time();
    if (!e->first[thread_index].at)
      e->first[thread_index].at = t0;
    run_kernel(&e->state[node], e->in[node].data(), e->out[node], e->frames);
    uint64_t t1 = mach_absolute_time();
    e->first[thread_index].busy += t1 - t0;
    e->first[thread_index].last = t1;
    return;
  }
  run_kernel(&e->state[node], e->in[node].data(), e->out[node], e->frames);
}

} // namespace

Engine *make_supernova() { return new Supernova(); }

} // namespace bench
