// VCV Rack's engine model, ported from Rack v2 src/engine/Engine.cpp
// (commit 061ccf63, GPLv3 — see README "Licensing"). The barrier types and the
// worker / frame loops below follow that file line for line; only Rack's
// Module/Cable/Port classes are replaced by the benchmark's kernels.
//
// Rack does not schedule a DAG at all. It advances the whole patch ONE SAMPLE
// at a time: every thread races through a shared module index, then the
// engine thread copies every cable's output to its input. A cable is
// therefore a one-sample delay, which is what frees Rack from ordering
// modules (and what lets it patch feedback loops). Threads meet at two
// barriers per sample.
//
// Consequences for this benchmark, both inherent to the model:
//   * its output is the same graph with one sample of latency per cable, so
//     it is exempt from the bit-level checksum comparison;
//   * kernels run with n = 1, as a Rack module's process() does.
#include "spec.h"

#include <atomic>
#include <condition_variable>
#include <memory>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <mutex>
#include <os/workgroup.h>
#include <pthread.h>

namespace bench {
namespace {

inline void cpuPause() {
#if defined(__aarch64__)
  __asm__ __volatile__("yield");
#else
  __builtin_ia32_pause();
#endif
}

// --- Rack: SpinBarrier ------------------------------------------------------
struct SpinBarrier {
  size_t threads = 0;
  std::atomic<size_t> count{0};
  std::atomic<size_t> phase{0};

  void setThreads(size_t t) { threads = t; }

  void wait() {
    size_t currentPhase = phase.load(std::memory_order_acquire);
    if (count.fetch_add(1, std::memory_order_acq_rel) + 1 >= threads) {
      count.store(0, std::memory_order_release);
      phase.fetch_add(1, std::memory_order_release);
      return;
    }
    while (true) {
      if (phase.load(std::memory_order_acquire) != currentPhase)
        return;
      cpuPause();
    }
  }
};

// --- Rack: HybridBarrier ----------------------------------------------------
struct HybridBarrier {
  size_t threads = 0;
  std::atomic<size_t> count{0};
  std::atomic<size_t> phase{0};
  std::atomic<bool> yielded{false};
  std::mutex mutex;
  std::condition_variable cv;

  void setThreads(size_t t) { threads = t; }
  void yield() { yielded.store(true, std::memory_order_release); }

  void wait() {
    size_t currentPhase = phase.load(std::memory_order_acquire);
    if (count.fetch_add(1, std::memory_order_acq_rel) + 1 >= threads) {
      count.store(0, std::memory_order_release);
      if (yielded.load(std::memory_order_acquire)) {
        std::unique_lock<std::mutex> lock(mutex);
        yielded.store(false, std::memory_order_release);
        phase.fetch_add(1, std::memory_order_release);
        cv.notify_all();
        return;
      }
      phase.fetch_add(1, std::memory_order_release);
      return;
    }
    while (true) {
      if (phase.load(std::memory_order_acquire) != currentPhase)
        return;
      if (yielded.load(std::memory_order_acquire))
        break;
      cpuPause();
    }
    std::unique_lock<std::mutex> lock(mutex);
    cv.wait(lock, [&] {
      return phase.load(std::memory_order_acquire) != currentPhase;
    });
  }
};

// Stand-in for rack::engine::Module: one heap object per module, per-sample
// input and output "voltages".
struct Module {
  NodeState st;
  std::vector<float> in;
  std::vector<const float *> inPtrs;
  float out = 0.0f;
};

struct Cable {
  const float *output;
  float *input;
};

struct Rack final : Engine {
  std::vector<std::unique_ptr<Module>> modules;
  std::vector<Cable> cables;
  SpinBarrier engineBarrier;
  HybridBarrier workerBarrier;
  std::atomic<int> workerModuleIndex{0};
  std::vector<pthread_t> workers;
  std::atomic<bool> running{true};
  int threadCount = 1;
  Module *sink = nullptr;
  bool boostWorkers = false; // variant "rt": not something Rack does
  double periodNs = 0;

  // Engine_stepWorker
  void stepWorker() {
    int modulesLen = (int)modules.size();
    while (true) {
      int i = workerModuleIndex++;
      if (i >= modulesLen)
        break;
      Module *m = modules[(size_t)i].get();
      run_kernel(&m->st, m->inPtrs.data(), &m->out, 1);
    }
  }

  // Engine_stepFrameCables (every input here has exactly one cable)
  void stepFrameCables() {
    for (const Cable &c : cables) {
      float v = *c.output;
      *c.input = std::isfinite(v) ? v : 0.0f;
    }
  }

  // EngineWorker::run
  static void *workerRun(void *p) {
    Rack *that = (Rack *)p;
    os_workgroup_join_token_s token;
    bool joined = false;
    if (that->boostWorkers) {
      mach_timebase_info_data_t tb;
      mach_timebase_info(&tb);
      auto abs = [&](double ns) { return (uint32_t)(ns * tb.denom / tb.numer); };
      thread_time_constraint_policy_data_t pol;
      pol.period = abs(that->periodNs);
      pol.computation = abs(that->periodNs * 0.5);
      pol.constraint = abs(that->periodNs);
      pol.preemptible = 1;
      thread_policy_set(pthread_mach_thread_np(pthread_self()),
                        THREAD_TIME_CONSTRAINT_POLICY, (thread_policy_t)&pol,
                        THREAD_TIME_CONSTRAINT_POLICY_COUNT);
      if (g_workgroup)
        joined = os_workgroup_join((os_workgroup_t)g_workgroup, &token) == 0;
    }
    struct Leave {
      bool joined;
      os_workgroup_join_token_s *token;
      ~Leave() {
        if (joined)
          os_workgroup_leave((os_workgroup_t)g_workgroup, token);
      }
    } leave{joined, &token};
    while (true) {
      that->engineBarrier.wait();
      if (!that->running.load(std::memory_order_acquire))
        return nullptr;
      that->stepWorker();
      that->workerBarrier.wait();
    }
  }

  void build(const Spec &spec, int block, int sr, int threads,
             const std::string &variant) override {
    boostWorkers = (variant == "rt");
    periodNs = 1e9 * (double)block / (double)sr;
    for (const NodeSpec &n : spec.nodes) {
      auto m = std::make_unique<Module>();
      m->st = n.init;
      m->in.assign(n.inputs.size(), 0.0f);
      for (size_t k = 0; k < n.inputs.size(); k++)
        m->inPtrs.push_back(&m->in[k]);
      modules.push_back(std::move(m));
    }
    for (size_t i = 0; i < spec.nodes.size(); i++)
      for (size_t k = 0; k < spec.nodes[i].inputs.size(); k++)
        cables.push_back({&modules[(size_t)spec.nodes[i].inputs[k]]->out,
                          &modules[i]->in[k]});
    sink = modules.back().get();

    // Engine_relaunchWorkers. As in Rack, workers are plain pthreads with no
    // priority or workgroup setup of their own — unless the "rt" variant asks
    // for the realtime policy and audio workgroup the other engines' helpers
    // get, to show the model's cost separately from that omission.
    threadCount = threads;
    engineBarrier.setThreads((size_t)threadCount);
    workerBarrier.setThreads((size_t)threadCount);
    workers.resize((size_t)(threadCount - 1));
    for (pthread_t &t : workers)
      pthread_create(&t, nullptr, workerRun, this);
  }

  // Engine::stepBlock -> Engine_stepFrame per sample, then yieldWorkers()
  void process(float *dst, int n) override {
    for (int f = 0; f < n; f++) {
      workerModuleIndex = 0;
      engineBarrier.wait();
      stepWorker();
      workerBarrier.wait();
      stepFrameCables();
      dst[f] = sink->out;
    }
    workerBarrier.yield();
  }

  void shutdown() override {
    running.store(false, std::memory_order_release);
    engineBarrier.wait();
    for (pthread_t &t : workers)
      pthread_join(t, nullptr);
  }
};

} // namespace

Engine *make_rack() { return new Rack(); }

} // namespace bench
