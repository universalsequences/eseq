// agbench: time one engine on one workload and print a JSON line.
//
//   agbench --engine audiograph --workload mixer --threads 4 --block 128 \
//           --mode paced --blocks 3000
//   agbench --engine supernova --workload spec:specs/project.agspec --block 512
//
// Modes
//   paced  the caller sleeps until each block's deadline, exactly like a
//          device callback. Helper threads go idle between blocks, so this
//          includes the cost of waking them — the number that decides whether
//          audio glitches. This is the headline mode.
//   flat   blocks run back to back (an offline bounce). Helpers never go
//          cold, so this isolates steady-state scheduling throughput.
#include "spec.h"

#include <AudioToolbox/AudioWorkInterval.h>
#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <mach/mach.h>
#include <os/workgroup.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <pthread.h>
#include <string>
#include <sys/resource.h>
#include <vector>

using namespace bench;

void *bench::g_workgroup = nullptr;

static mach_timebase_info_data_t g_tb;

static uint64_t now_ns() {
  return mach_absolute_time() * g_tb.numer / g_tb.denom;
}
static uint64_t ns_to_abs(uint64_t ns) { return ns * g_tb.denom / g_tb.numer; }

static double cpu_seconds() {
  struct rusage ru;
  getrusage(RUSAGE_SELF, &ru);
  return (double)ru.ru_utime.tv_sec + (double)ru.ru_utime.tv_usec * 1e-6 +
         (double)ru.ru_stime.tv_sec + (double)ru.ru_stime.tv_usec * 1e-6;
}

// Give the calling ("audio callback") thread the same Mach time-constraint
// policy CoreAudio gives a real IO thread, for every engine alike.
static bool promote_caller(double period_ns) {
  thread_time_constraint_policy_data_t pol;
  pol.period = (uint32_t)ns_to_abs((uint64_t)period_ns);
  pol.computation = (uint32_t)ns_to_abs((uint64_t)(period_ns * 0.5));
  pol.constraint = (uint32_t)ns_to_abs((uint64_t)period_ns);
  pol.preemptible = 1;
  return thread_policy_set(pthread_mach_thread_np(pthread_self()),
                           THREAD_TIME_CONSTRAINT_POLICY, (thread_policy_t)&pol,
                           THREAD_TIME_CONSTRAINT_POLICY_COUNT) == KERN_SUCCESS;
}

static void demote_caller() {
  thread_standard_policy_data_t pol;
  thread_policy_set(pthread_mach_thread_np(pthread_self()),
                    THREAD_STANDARD_POLICY, (thread_policy_t)&pol,
                    THREAD_STANDARD_POLICY_COUNT);
}

static double pct(const std::vector<double> &sorted, double p) {
  size_t i = (size_t)((double)(sorted.size() - 1) * p + 0.5);
  return sorted[std::min(i, sorted.size() - 1)];
}

int main(int argc, char **argv) {
  mach_timebase_info(&g_tb);

  std::string engine = "audiograph", workload = "mixer", mode = "paced",
              variant;
  int threads = 4, block = 128, sr = 48000, blocks = 3000, warmup = 300;
  int p1 = -1, p2 = -1, use_wg = -1;
  for (int i = 1; i + 1 < argc; i += 2) {
    std::string k = argv[i], v = argv[i + 1];
    if (k == "--engine")
      engine = v;
    else if (k == "--variant")
      variant = v;
    else if (k == "--workload")
      workload = v;
    else if (k == "--mode")
      mode = v;
    else if (k == "--threads")
      threads = atoi(v.c_str());
    else if (k == "--block")
      block = atoi(v.c_str());
    else if (k == "--blocks")
      blocks = atoi(v.c_str());
    else if (k == "--warmup")
      warmup = atoi(v.c_str());
    else if (k == "--workgroup")
      use_wg = atoi(v.c_str());
    else if (k == "--p1")
      p1 = atoi(v.c_str());
    else if (k == "--p2")
      p2 = atoi(v.c_str());
    else {
      fprintf(stderr, "unknown option %s\n", k.c_str());
      return 2;
    }
  }

  Spec spec;
  if (workload == "fm")
    spec = make_fm(p1 > 0 ? p1 : 1000);
  else if (workload == "chains")
    spec = make_chains(p1 > 0 ? p1 : 64, p2 > 0 ? p2 : 32);
  else if (workload == "mixer")
    spec = make_mixer(p1 > 0 ? p1 : 64, p2 > 0 ? p2 : 8);
  else if (workload == "dag")
    spec = make_dag(p1 > 0 ? p1 : 20, p2 > 0 ? p2 : 50);
  else if (workload.rfind("spec:", 0) == 0) {
    // spec:PATH replays a graph captured from a real project.
    spec = load_spec(workload.substr(5));
    workload = spec.name;
  } else {
    fprintf(stderr, "unknown workload %s\n", workload.c_str());
    return 2;
  }

  Engine *e = nullptr;
  if (engine == "serial")
    e = make_serial();
  else if (engine == "audiograph")
    e = make_audiograph();
  else if (engine == "tracktion")
    e = make_tracktion();
  else if (engine == "taskflow")
    e = make_taskflow();
  else if (engine == "supernova")
    e = make_supernova();
  else if (engine == "ossia")
    e = make_ossia();
  else if (engine == "rack")
    e = make_rack();
  else {
    fprintf(stderr, "unknown engine %s\n", engine.c_str());
    return 2;
  }

  const double period_ns = 1e9 * (double)block / (double)sr;
  const bool paced = (mode == "paced");

  // Paced runs get an audio workgroup by default — the same object CoreAudio
  // hands a device client, so the kernel knows the caller and the engine's
  // helpers share one deadline. The caller joins it and brackets each block.
  os_workgroup_interval_t wg = nullptr;
  os_workgroup_join_token_s wg_token;
  if (use_wg < 0)
    use_wg = paced ? 1 : 0;
  if (use_wg) {
    wg = AudioWorkIntervalCreate("agbench", OS_CLOCK_MACH_ABSOLUTE_TIME,
                                 nullptr);
    if (!wg || os_workgroup_join(wg, &wg_token) != 0) {
      fprintf(stderr, "could not create/join audio workgroup\n");
      return 1;
    }
    g_workgroup = wg;
  }

  e->build(spec, block, sr, threads, variant);

  // Paced: realtime time-constraint, like a device IO thread. Flat: plain
  // timeshare — a time-constraint thread that never sleeps gets demoted by
  // the kernel mid-run, which would show up as bogus multi-ms spikes. (Some
  // engines promote the thread that creates their pool, so reset explicitly.)
  bool rt = paced ? promote_caller(period_ns) : (demote_caller(), false);

  std::vector<float> out((size_t)block, 0.0f);
  std::vector<double> us((size_t)blocks);
  // Checksum over the first blocks: every engine must render the same audio.
  double checksum = 0.0;
  int checksum_blocks = std::min(warmup, 64);

  uint64_t deadline = mach_absolute_time();
  const uint64_t period_abs = ns_to_abs((uint64_t)period_ns);

  double cpu0 = 0, wall0 = 0;
  for (int b = -warmup; b < blocks; b++) {
    if (b == 0) {
      cpu0 = cpu_seconds();
      wall0 = (double)now_ns() * 1e-9;
    }
    if (paced) {
      deadline += period_abs;
      uint64_t now = mach_absolute_time();
      if (now > deadline) // overran: resync to the next period, as a device would
        deadline = now;
      else
        mach_wait_until(deadline);
    }
    uint64_t t0 = mach_absolute_time();
    if (wg)
      os_workgroup_interval_start(wg, t0, t0 + period_abs, nullptr);
    e->process(out.data(), block);
    uint64_t t1 = mach_absolute_time();
    if (wg)
      os_workgroup_interval_finish(wg, nullptr);
    if (b >= 0)
      us[(size_t)b] = (double)((t1 - t0) * g_tb.numer / g_tb.denom) * 1e-3;
    else if (b + warmup < checksum_blocks)
      for (int i = 0; i < block; i++)
        checksum += fabs((double)out[(size_t)i]);
  }
  double cpu1 = cpu_seconds();
  double wall1 = (double)now_ns() * 1e-9;

  e->shutdown();
  if (wg)
    os_workgroup_leave(wg, &wg_token);

  std::vector<double> sorted = us;
  std::sort(sorted.begin(), sorted.end());
  double sum = 0;
  int misses = 0;
  const double period_us = period_ns * 1e-3;
  for (double v : us) {
    sum += v;
    misses += (v > period_us);
  }

  printf("{\"engine\":\"%s\",\"variant\":\"%s\",\"workload\":\"%s\","
         "\"mode\":\"%s\",\"threads\":%d,\"block\":%d,\"sr\":%d,"
         "\"nodes\":%zu,\"edges\":%zu,\"blocks\":%d,\"caller_rt\":%s,"
         "\"workgroup\":%d,"
         "\"period_us\":%.2f,\"mean_us\":%.3f,\"min_us\":%.3f,"
         "\"p50_us\":%.3f,\"p90_us\":%.3f,\"p99_us\":%.3f,\"p999_us\":%.3f,"
         "\"max_us\":%.3f,\"misses\":%d,\"cpu_pct\":%.1f,"
         "\"checksum\":%.6f}\n",
         engine.c_str(), variant.c_str(), workload.c_str(), mode.c_str(),
         threads, block, sr, spec.nodes.size(), spec.edges(), blocks,
         rt ? "true" : "false", use_wg, period_us, sum / (double)blocks, sorted.front(),
         pct(sorted, 0.50), pct(sorted, 0.90), pct(sorted, 0.99),
         pct(sorted, 0.999), sorted.back(), misses,
         100.0 * (cpu1 - cpu0) / (wall1 - wall0), checksum);
  return 0;
}
