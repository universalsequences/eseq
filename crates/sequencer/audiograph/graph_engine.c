#include "graph_engine.h"
#include "graph_edit.h"
#include "graph_nodes.h"
#include "graph_profile.h"
#include <assert.h>
#include <errno.h>
#include <math.h>
#include <sched.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/syscall.h>
#endif
#if defined(__x86_64__) || defined(__i386__)
#include <pmmintrin.h>
#endif

// On Apple platforms, enable QoS hints for worker threads to reduce jitter.
#ifdef __APPLE__
#if __has_include(<pthread/qos.h>)
#include <pthread/qos.h>
#endif
#if __has_include(<os/workgroup.h>)
#include <os/workgroup.h>
#define HAVE_OS_WORKGROUP 1
#endif
#if __has_include(<mach/mach.h>)
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#define HAVE_MACH_RT 1
#endif
#endif

// ===================== Forward Declarations =====================

// Only control threads take this lock. Workers acknowledge through atomics.
static pthread_mutex_t workgroup_control_mutex = PTHREAD_MUTEX_INITIALIZER;

void bind_and_run_live(LiveGraph *lg, int nid, int nframes);
static void init_pending_and_seed(LiveGraph *lg);
void process_live_block(LiveGraph *lg, int nframes);
static inline void execute_and_fanout(LiveGraph *lg, int32_t nid, int nframes);
static inline bool try_execute_ready_node(LiveGraph *lg, int32_t nid,
                                          int nframes);
static inline void schedule_ready_node(LiveGraph *lg, int32_t nid, int nframes);
static inline bool next_source_node(LiveGraph *lg, int *next, int *end,
                                    int32_t *nid);
static void wait_for_block_start_or_shutdown(int worker_index, int workgroup_version);
static void rebuild_invalid_io_caches(LiveGraph *lg, int nframes);
static int choose_active_worker_count(LiveGraph *lg);

#ifndef AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
#define AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS 0
#endif

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
#define PENDING_RUNNING_SENTINEL (-2)
#define PENDING_DONE_SENTINEL (-3)
#define COMPLETION_LOG_CAPACITY 64
#endif

// ===================== Global Engine Instance =====================

Engine g_engine;
_Atomic uint64_t g_param_push_count = 0;
_Atomic uint64_t g_param_push_fail_count = 0;
_Atomic uint64_t g_block_event_push_count = 0;
_Atomic uint64_t g_block_event_push_fail_count = 0;

// Worker threads should be less aggressive than the audio callback thread.
// The audio thread still actively helps drain the graph, but idle helper
// workers back off quickly instead of burning CPU polling an empty ready queue.
#ifndef AUDIOGRAPH_WORKER_EMPTY_SPINS
#define AUDIOGRAPH_WORKER_EMPTY_SPINS 8
#endif

#ifndef AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US
#define AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US 50
#endif

#ifndef AUDIOGRAPH_CALLBACK_EMPTY_SPINS
#define AUDIOGRAPH_CALLBACK_EMPTY_SPINS 64
#endif

// Critical-path-first scheduling: run the node that heads the longest
// remaining chain of work before anything else that is ready. 0 restores the
// old order (sources first, then first-in-first-out). With it on, ready
// nodes are taken before unclaimed sources even before any cost is known.
#ifndef AUDIOGRAPH_CRITICAL_PATH_FIRST
#define AUDIOGRAPH_CRITICAL_PATH_FIRST 1
#endif

// Worker count from measured work. Threads woken for a block is the smaller
// of two estimates, and never more than the node-count limit:
//   - total node time / GRAIN_US: a thread is only worth waking for about
//     that much work;
//   - FACTOR * total node time / longest chain. The longest chain is the
//     least time a block can take, so total / chain is how many threads the
//     work can keep busy; the factor leaves spare threads, because a chain's
//     next node should not have to wait for one.
// The total is the recent peak, not the average. FACTOR 0 disables both. A
// block that has run for more than
// ESCALATE_PERCENT of its own duration with a reduced count wakes the rest
// there and then, and the next HOLD_BLOCKS blocks use the full count while
// costs are re-measured.
#ifndef AUDIOGRAPH_WORK_THREADS_FACTOR
#define AUDIOGRAPH_WORK_THREADS_FACTOR 3.0f
#endif
#ifndef AUDIOGRAPH_WORK_GRAIN_US
#define AUDIOGRAPH_WORK_GRAIN_US 500.0f
#endif
#ifndef AUDIOGRAPH_WORK_ESCALATE_PERCENT
#define AUDIOGRAPH_WORK_ESCALATE_PERCENT 30
#endif
#ifndef AUDIOGRAPH_WORK_HOLD_BLOCKS
#define AUDIOGRAPH_WORK_HOLD_BLOCKS 32
#endif
// Blocks at the full count after the host announces a change of load: long
// enough for the regular timing to see the new work at least once.
#define AUDIOGRAPH_WORK_EXPECT_HOLD_BLOCKS (AUDIOGRAPH_COST_MEASURE_PERIOD + 8)
// Measured blocks (one in COST_MEASURE_PERIOD, so about half a minute at 512
// frames) the remembered peak of work stands before it starts to fade.
#ifndef AUDIOGRAPH_WORK_PEAK_HOLD
#define AUDIOGRAPH_WORK_PEAK_HOLD 24
#endif

// Nodes are timed during the first few parallel blocks after a topology
// change and then on one block in this many. Timing costs two clock reads per
// node, so it is kept off most blocks.
#ifndef AUDIOGRAPH_COST_MEASURE_PERIOD
#define AUDIOGRAPH_COST_MEASURE_PERIOD 128
#endif
#define AUDIOGRAPH_COST_MEASURE_WARMUP 4

// Polls before the callback's FIRST park after it last found work. The usual
// reason it runs dry is that the block is nearly over and the workers are
// finishing their last nodes, tens of microseconds away; a park there costs a
// kernel wake (~10 us) that lands directly on the block time. Later parks in
// the same dry spell use the short count above, so a long wait behind heavy
// nodes still sleeps instead of spinning. ~4 ns per poll.
#ifndef AUDIOGRAPH_CALLBACK_FIRST_EMPTY_SPINS
#define AUDIOGRAPH_CALLBACK_FIRST_EMPTY_SPINS 4096
#endif

#ifndef AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US
// macOS live measurements support a short completion-aware callback wait.
// Retain Linux's existing policy until its realtime scheduling is measured.
#ifdef __APPLE__
#define AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US 50
#else
#define AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US 0
#endif
#endif

#ifdef AUDIOGRAPH_EXPERIMENTS
// Overrides are configured once, before starting the engine, and are absent
// from ordinary builds. The benchmark always supplies all policy values.
static int experiment_worker_spins = AUDIOGRAPH_WORKER_EMPTY_SPINS;
static int experiment_worker_wait_us = AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US;
static int experiment_callback_spins = AUDIOGRAPH_CALLBACK_EMPTY_SPINS;
static int experiment_callback_wait_us = AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US;
extern int audiograph_experiment_queue_hint;
static float experiment_work_threads_factor = -1.0f; // < 0: compiled default
static float experiment_work_grain_us = -1.0f;
void audiograph_configure_experiment(int worker_spins, int worker_wait_us,
                                    int callback_spins, int callback_wait_us,
                                    int queue_hint) {
  assert(worker_spins >= 1 && worker_wait_us >= 1 && callback_spins >= 1 &&
         callback_wait_us >= 0);
  experiment_worker_spins = worker_spins;
  experiment_worker_wait_us = worker_wait_us;
  experiment_callback_spins = callback_spins;
  experiment_callback_wait_us = callback_wait_us;
  audiograph_experiment_queue_hint = queue_hint;
  const char *factor = getenv("AUDIOGRAPH_WORK_THREADS_FACTOR");
  if (factor)
    experiment_work_threads_factor = (float)atof(factor);
  const char *grain = getenv("AUDIOGRAPH_WORK_GRAIN_US");
  if (grain)
    experiment_work_grain_us = (float)atof(grain);
}
#undef AUDIOGRAPH_WORKER_EMPTY_SPINS
#undef AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US
#undef AUDIOGRAPH_CALLBACK_EMPTY_SPINS
#undef AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US
#define AUDIOGRAPH_WORKER_EMPTY_SPINS experiment_worker_spins
#define AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US experiment_worker_wait_us
#define AUDIOGRAPH_CALLBACK_EMPTY_SPINS experiment_callback_spins
#define AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US experiment_callback_wait_us
#endif

// RealtimeKit requires RLIMIT_RTTIME and Linux kills the entire process when an
// SCHED_RR thread consumes that much CPU without a blocking syscall. Keep the
// checkpoint far below RealtimeKit's usual 200 ms ceiling.
#ifndef AUDIOGRAPH_RTKIT_CHECKPOINT_INTERVAL_NS
#define AUDIOGRAPH_RTKIT_CHECKPOINT_INTERVAL_NS 1000000ull
#endif

// Watchlist snapshots are useful for UI polling, but copying all watched node
// state every audio callback can be expensive. Direct process_live_block()
// callers still update every call; process_next_block() throttles snapshots.
#ifndef AUDIOGRAPH_WATCH_UPDATE_INTERVAL
#define AUDIOGRAPH_WATCH_UPDATE_INTERVAL 4
#endif

#ifndef AUDIOGRAPH_STALL_RECOVERY_TIMEOUT_NS
#define AUDIOGRAPH_STALL_RECOVERY_TIMEOUT_NS 50000000ull
#endif

// Two writes per popped job from every thread: keep it off the cache lines of
// the globals around it.
static struct {
  char pad_before[AG_CACHE_LINE];
  _Atomic int count;
  char pad_after[AG_CACHE_LINE];
} g_active_jobs;
#define g_active_job_count g_active_jobs.count
#ifdef __linux__
static EngineRtKitWorkerHook g_rtkit_worker_hook = NULL;
static EngineRtKitCallbackHook g_rtkit_callback_hook = NULL;
static _Atomic int g_rt_permission_warning_logged = 0;
static __thread uint64_t g_last_rtkit_checkpoint_ns = 0;
// Policy this thread last checkpointed with, so code that has no policy in
// scope (an inline successor chain) can checkpoint the same way.
static __thread int g_thread_checkpoint_policy = 0;

static inline int base_linux_scheduling_policy(int policy) {
#ifdef SCHED_RESET_ON_FORK
  return policy & ~SCHED_RESET_ON_FORK;
#else
  return policy;
#endif
}

static inline void checkpoint_rtkit_cpu_budget(int policy) {
  g_thread_checkpoint_policy = policy;
  if (base_linux_scheduling_policy(policy) != SCHED_RR)
    return;

  uint64_t now_ns = nsec_now();
  if (g_last_rtkit_checkpoint_ns == 0) {
    g_last_rtkit_checkpoint_ns = now_ns;
    return;
  }
  if (now_ns - g_last_rtkit_checkpoint_ns <
      AUDIOGRAPH_RTKIT_CHECKPOINT_INTERVAL_NS) {
    return;
  }

  // A positive nanosleep is a blocking syscall even at this deliberately tiny
  // duration. Besides yielding to the other graph threads, it resets Linux's
  // RLIMIT_RTTIME accounting. This is only used for RealtimeKit's SCHED_RR;
  // direct SCHED_FIFO scheduling retains its existing hot path.
  struct timespec request = {.tv_sec = 0, .tv_nsec = 1};
  struct timespec remaining;
  int result;
  while ((result = nanosleep(&request, &remaining)) != 0 && errno == EINTR) {
    request = remaining;
  }
  if (result == 0)
    g_last_rtkit_checkpoint_ns = nsec_now();
}
#endif
static _Atomic uint64_t g_stall_recovery_count = 0;
static _Atomic uint64_t g_graph_trace_block_counter = 0;
static _Atomic uint32_t g_graph_trace_silent_streak = 0;
static _Atomic uint64_t g_param_apply_count = 0;
static _Atomic uint64_t g_param_drop_oob_count = 0;
static _Atomic uint64_t g_param_drop_nonfinite_count = 0;
static _Atomic uint64_t g_block_event_apply_count = 0;
static _Atomic uint64_t g_block_event_drop_stale_count = 0;
static _Atomic uint64_t g_block_event_drop_unsupported_count = 0;
static _Atomic uint64_t g_block_event_drop_invalid_count = 0;
static _Atomic uint64_t g_block_event_schedule_reject_count = 0;

static bool using_inline_in_cache(const RTNode *node) {
  return node->cached_inPtrs == (float **)node->cached_inInline;
}

static bool using_inline_out_cache(const RTNode *node) {
  return node->cached_outPtrs == (float **)node->cached_outInline;
}

// ===================== SUM Node Input Count Tracking =====================

// Thread-local storage for current node being processed
static __thread RTNode *g_current_processing_node = NULL;
static __thread LiveGraph *g_current_processing_graph = NULL;

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS || defined(AUDIOGRAPH_EXPERIMENTS)
static __thread int g_current_execution_slot = 0;
#endif

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
#define MAX_TRACKED_EXECUTION_SLOTS 65
static _Atomic int g_inflight_node_ids[MAX_TRACKED_EXECUTION_SLOTS];
static _Atomic uint64_t g_completion_seq = 0;
static _Atomic int g_completed_jobs = 0;
static _Atomic int g_completion_log_nodes[COMPLETION_LOG_CAPACITY];
static _Atomic uint64_t g_completion_log_seq[COMPLETION_LOG_CAPACITY];

static void dump_inflight_nodes(LiveGraph *lg) {
  fprintf(stderr, "[audiograph] in-flight node dump begin\n");
  for (int slot = 0; slot < MAX_TRACKED_EXECUTION_SLOTS; slot++) {
    int nid = atomic_load_explicit(&g_inflight_node_ids[slot], memory_order_acquire);
    if (nid < 0 || !lg || nid >= lg->node_count) {
      continue;
    }
    RTNode *node = &lg->nodes[nid];
    fprintf(stderr, "[audiograph] in-flight slot=%d node=%d logical=%llu name=%s\n",
            slot, nid, (unsigned long long)node->logical_id,
            node->debug_name ? node->debug_name : "<unnamed>");
  }
  fprintf(stderr, "[audiograph] in-flight node dump end\n");
}

static void dump_completion_log(LiveGraph *lg) {
  int completed_jobs =
      atomic_load_explicit(&g_completed_jobs, memory_order_acquire);
  uint64_t completion_seq =
      atomic_load_explicit(&g_completion_seq, memory_order_acquire);
  fprintf(stderr,
          "[audiograph] completion summary completed_jobs=%d completion_seq=%llu\n",
          completed_jobs, (unsigned long long)completion_seq);
  fprintf(stderr, "[audiograph] completion log begin\n");

  uint64_t start_seq = 0;
  if (completion_seq > COMPLETION_LOG_CAPACITY) {
    start_seq = completion_seq - COMPLETION_LOG_CAPACITY;
  }
  for (uint64_t seq = start_seq; seq < completion_seq; seq++) {
    int slot = (int)(seq % COMPLETION_LOG_CAPACITY);
    uint64_t slot_seq =
        atomic_load_explicit(&g_completion_log_seq[slot], memory_order_acquire);
    if (slot_seq != seq + 1) {
      continue;
    }
    int nid =
        atomic_load_explicit(&g_completion_log_nodes[slot], memory_order_acquire);
    if (!lg || nid < 0 || nid >= lg->node_count) {
      fprintf(stderr,
              "[audiograph] completion seq=%llu nid=%d INVALID\n",
              (unsigned long long)seq, nid);
      continue;
    }
    RTNode *node = &lg->nodes[nid];
    fprintf(stderr,
            "[audiograph] completion seq=%llu nid=%d logical=%llu name=%s\n",
            (unsigned long long)seq, nid, (unsigned long long)node->logical_id,
            node->debug_name ? node->debug_name : "<unnamed>");
  }
  fprintf(stderr, "[audiograph] completion log end\n");
}

static inline bool claim_ready_node(LiveGraph *lg, int32_t nid) {
  if (!lg || nid < 0 || nid >= lg->node_count) {
    return false;
  }
  int expected = 0;
  if (atomic_compare_exchange_strong_explicit(&lg->sched.pending[nid], &expected,
                                              PENDING_RUNNING_SENTINEL,
                                              memory_order_acq_rel,
                                              memory_order_acquire)) {
    return true;
  }

  RTNode *node = &lg->nodes[nid];
  fprintf(stderr,
          "[audiograph] WARN: duplicate/spurious ready pop nid=%d logical=%llu pending=%d name=%s\n",
          nid, (unsigned long long)node->logical_id, expected,
          node->debug_name ? node->debug_name : "<unnamed>");
  return false;
}
#endif

/* Read-only view of another node's state for the kernel that is running now.
 * Graph edits and param messages are applied between node executions, so the
 * returned memory is stable for the duration of the caller's process call.
 * Callers must only read cells the target's own kernel does not write (its
 * params), since the target may run concurrently on another worker unless a
 * graph edge orders it after the caller. NULL outside a kernel, for unknown
 * or reused ids, and for nodes without state. */
const float *ap_graph_node_state(uint64_t logical_id, int *out_slots) {
  LiveGraph *lg = g_current_processing_graph;
  if (!lg || logical_id >= (uint64_t)lg->node_count)
    return NULL;
  RTNode *node = &lg->nodes[logical_id];
  if (!node->state || node->logical_id != logical_id)
    return NULL;
  if (out_slots)
    *out_slots = (int)(node->state_size / sizeof(float));
  return (const float *)node->state;
}

/* Changes whenever the running node's input/output buffers are rebound, so a
 * kernel may keep facts about what its own output buffers still hold (only a
 * buffer's source node writes it) and skip rewriting identical contents.
 * Zero outside a kernel. */
uint32_t ap_current_node_io_generation(void) {
  return g_current_processing_node ? g_current_processing_node->io_generation : 0;
}

/* Changes whenever a param or bulk state write lands in the running node's
 * state, so a kernel that caches a fact about its state (a tail-sleep quiet
 * run) can tell the host touched it. Zero outside a kernel. */
uint32_t ap_current_node_state_writes(void) {
  return g_current_processing_node ? g_current_processing_node->state_writes : 0;
}

/* ===================== Silence propagation =====================
 * A kernel whose inputs are all declared silent may skip its DSP and declare
 * its own outputs silent (after making sure they hold zeros), so idle buses,
 * sends and meters cost almost nothing. Only opted-in kernels declare
 * silence; a kernel that never declares leaves its edges "not silent". */

static inline LiveEdge *current_edge(LiveGraph *lg, const int32_t *ids, int count, int port) {
  if (!lg || !ids || port < 0 || port >= count)
    return NULL;
  int eid = ids[port];
  if (eid < 0 || eid >= lg->edge_capacity || !lg->edges[eid].buf)
    return NULL;
  return &lg->edges[eid];
}

/* True when every input port reads silence: unconnected (the shared silence
 * buffer) or fed by a source that declared this block silent. False outside
 * a kernel. */
int ap_inputs_silent(void) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  if (!node || !lg)
    return 0;
  for (int port = 0; port < node->nInputs; port++) {
    LiveEdge *edge = current_edge(lg, node->inEdgeId, node->nInputs, port);
    if (edge && edge->silent_pass != lg->render_pass)
      return 0;
  }
  return 1;
}

/* True when input `port` reads silence this block: unconnected, or fed by a
 * source that declared it silent. False outside a kernel. */
int ap_input_silent(int port) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  if (!node || !lg || port < 0 || port >= node->nInputs)
    return 0;
  LiveEdge *edge = current_edge(lg, node->inEdgeId, node->nInputs, port);
  return !edge || edge->silent_pass == lg->render_pass;
}

/* Declare output `port` all zeros for this block. The caller must have made
 * the buffer zero (ap_output_was_silent tells when it already is). Zeros
 * past this pass's frames survive from a silent previous pass, so the
 * covered span only grows while the edge stays silent. */
void ap_set_output_silent(int port) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  LiveEdge *edge = current_edge(lg, node ? node->outEdgeId : NULL, node ? node->nOutputs : 0, port);
  if (!edge)
    return;
  int covered = lg->render_nframes;
  if (edge->silent_pass + 1 == lg->render_pass && edge->silent_frames > covered)
    covered = edge->silent_frames;
  edge->silent_pass = lg->render_pass;
  edge->silent_frames = covered;
}

/* True when output `port` still holds zeros over all of this pass's frames:
 * declared silent last pass across at least as many frames as this one. */
int ap_output_was_silent(int port) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  LiveEdge *edge = current_edge(lg, node ? node->outEdgeId : NULL, node ? node->nOutputs : 0, port);
  return edge && edge->silent_pass + 1 == lg->render_pass &&
         edge->silent_frames >= lg->render_nframes;
}

/* Zero every output that is not already zero and declare it silent. */
void ap_emit_silence(float *const *out, int n) {
  RTNode *node = g_current_processing_node;
  if (!node || !out)
    return;
  for (int port = 0; port < node->nOutputs; port++) {
    if (!out[port])
      continue;
    if (!ap_output_was_silent(port))
      memset(out[port], 0, sizeof(float) * (size_t)n);
    ap_set_output_silent(port);
  }
}

/* ===================== Declared lane shapes =====================
 * A source may tell its consumers, for one render pass, that an output
 * buffer has a shape they can summarize without reading every frame. The
 * buffer itself is always fully written; a shape is only a promise about it,
 * so a consumer that ignores shapes reads the same values.
 *
 * AP_SHAPE_CONSTANT:   every frame of the pass holds the value at frame 0.
 * AP_SHAPE_PHASE_RAMP: every value is in [0, 1); consecutive frames rise by
 *                      less than 0.5 except at most one wrap, which falls by
 *                      more than 0.5; and the pass's total rise is under 0.5,
 *                      so the last frame is below the first iff it wrapped.
 *
 * Used by gatepitch for its control lanes and bar clock so an idle voice
 * modulator need not scan them (eseq-ka5t.16). */
void ap_set_output_shape(int port, int shape) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  LiveEdge *edge = current_edge(lg, node ? node->outEdgeId : NULL, node ? node->nOutputs : 0, port);
  if (!edge)
    return;
  edge->shape_pass = lg->render_pass;
  edge->shape = shape;
}

/* The shape input `port` was declared with this pass: AP_SHAPE_CONSTANT for
 * an unconnected port (the shared zero buffer) or a declared-silent one,
 * else the source's declaration, else AP_SHAPE_NONE (also outside a
 * kernel). */
int ap_input_shape(int port) {
  RTNode *node = g_current_processing_node;
  LiveGraph *lg = g_current_processing_graph;
  if (!node || !lg || port < 0 || port >= node->nInputs)
    return AP_SHAPE_NONE;
  LiveEdge *edge = current_edge(lg, node->inEdgeId, node->nInputs, port);
  if (!edge || edge->silent_pass == lg->render_pass)
    return AP_SHAPE_CONSTANT;
  return edge->shape_pass == lg->render_pass ? edge->shape : AP_SHAPE_NONE;
}

int ap_current_node_ninputs(void) {
  if (g_current_processing_node) {
    return g_current_processing_node->nInputs;
  }
  return 0; // fallback
}

int ap_current_node_noutputs(void) {
  return g_current_processing_node ? g_current_processing_node->nOutputs : 0;
}

void initialize_engine(int block_Size, int sample_rate) {
  g_engine.blockSize = block_Size;
  g_engine.sampleRate = sample_rate;
  atomic_store_explicit(&g_engine.oswg, NULL, memory_order_relaxed);
  atomic_store_explicit(&g_engine.oswg_join_pending, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.oswg_join_remaining, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.oswg_version, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.rt_scheduling, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.rt_priority, 20, memory_order_relaxed);
  g_engine.workerPolicies = NULL;
  g_engine.workerPriorities = NULL;
  g_engine.workerWorkgroupErrors = NULL;
  atomic_store_explicit(&g_engine.workerStartupCount, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPolicy, ENGINE_SCHED_POLICY_UNKNOWN,
                        memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPriority, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackReported, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.graph_log, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.activeWorkerLimit, 0, memory_order_relaxed);
  atomic_store_explicit(&g_active_job_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_stall_recovery_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_graph_trace_block_counter, 0, memory_order_relaxed);
  atomic_store_explicit(&g_graph_trace_silent_streak, 0, memory_order_relaxed);
  atomic_store_explicit(&g_param_push_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_param_push_fail_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_block_event_push_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_block_event_push_fail_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_param_apply_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_param_drop_oob_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_param_drop_nonfinite_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_block_event_apply_count, 0, memory_order_relaxed);
  atomic_store_explicit(&g_block_event_drop_stale_count, 0,
                        memory_order_relaxed);
  atomic_store_explicit(&g_block_event_drop_unsupported_count, 0,
                        memory_order_relaxed);
  atomic_store_explicit(&g_block_event_drop_invalid_count, 0,
                        memory_order_relaxed);
  atomic_store_explicit(&g_block_event_schedule_reject_count, 0,
                        memory_order_relaxed);
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  for (int i = 0; i < MAX_TRACKED_EXECUTION_SLOTS; i++) {
    atomic_store_explicit(&g_inflight_node_ids[i], -1, memory_order_relaxed);
  }
  atomic_store_explicit(&g_completion_seq, 0, memory_order_relaxed);
  atomic_store_explicit(&g_completed_jobs, 0, memory_order_relaxed);
  for (int i = 0; i < COMPLETION_LOG_CAPACITY; i++) {
    atomic_store_explicit(&g_completion_log_nodes[i], -1, memory_order_relaxed);
    atomic_store_explicit(&g_completion_log_seq[i], 0, memory_order_relaxed);
  }
#endif
}

// ===================== Graph Management =====================

// ===================== Parameter Application =====================

/* Params land at their state index only. (A legacy DGen mirror that copied
 * writes past the redzone, a leftover of the split read/write span, is gone:
 * the host keeps runtime cells there, see dgen_ffi.rs.) */
void apply_params(LiveGraph *g) {
  if (!g || !g->params)
    return;
  ParamMsg m;
  uint64_t applied = 0;
  while (params_pop(g->params, &m)) {
    // O(1) direct lookup: logical_id is used as the array index in apply_add_node
    int node_id = (int)m.logical_id;
    if (node_id >= 0 && node_id < g->node_count) {
      RTNode *node = &g->nodes[node_id];
      // Verify logical_id matches (safety check for deleted/reused slots)
      if (node->state && node->logical_id == m.logical_id) {
        float *memory = (float *)node->state;
        int state_slots = (int)(node->state_size / sizeof(float));
        if (m.idx >= (uint64_t)state_slots) {
          uint64_t dropped = atomic_fetch_add_explicit(
                                 &g_param_drop_oob_count, 1, memory_order_acq_rel) +
                             1;
          if (dropped <= 16 || (dropped % 128u) == 0) {
            fprintf(stderr,
                    "[audiograph] dropped out-of-range param logical=%llu idx=%llu state_slots=%d drops=%llu\n",
                    (unsigned long long)m.logical_id, (unsigned long long)m.idx,
                    state_slots, (unsigned long long)dropped);
          }
          continue;
        }
        if (!isfinite(m.fvalue)) {
          uint64_t dropped = atomic_fetch_add_explicit(
                                 &g_param_drop_nonfinite_count, 1,
                                 memory_order_acq_rel) +
                             1;
          if (dropped <= 16 || (dropped % 128u) == 0) {
            fprintf(stderr,
                    "[audiograph] dropped non-finite param logical=%llu idx=%llu value=%f drops=%llu\n",
                    (unsigned long long)m.logical_id, (unsigned long long)m.idx,
                    m.fvalue, (unsigned long long)dropped);
          }
          continue;
        }
        // Count only value-changing writes: a host re-pushing an unchanged
        // value (defaults, per-step p-lock restores) must not restart a
        // tail-sleeping node's quiet run. Bits, so -0.0 vs 0.0 still counts.
        uint32_t old_bits, new_bits;
        memcpy(&old_bits, &memory[m.idx], sizeof old_bits);
        memcpy(&new_bits, &m.fvalue, sizeof new_bits);
        if (old_bits != new_bits) {
          memory[m.idx] = m.fvalue;
          node->state_writes++;
        }
        applied++;
      }
    }
  }
  if (applied > 0) {
    atomic_fetch_add_explicit(&g_param_apply_count, applied, memory_order_acq_rel);
  }
}

static inline bool graph_block_event_less_or_equal(const GraphBlockEvent *a,
                                                   const GraphBlockEvent *b) {
  if (a->frame_offset != b->frame_offset)
    return a->frame_offset < b->frame_offset;
  return a->sequence <= b->sequence;
}

static void stable_sort_block_events(GraphBlockEvent *events,
                                     GraphBlockEvent *scratch, int count) {
  if (!events || !scratch || count <= 1)
    return;

  GraphBlockEvent *src = events;
  GraphBlockEvent *dst = scratch;
  bool src_is_events = true;
  for (int width = 1; width < count; width *= 2) {
    for (int left = 0; left < count; left += width * 2) {
      int mid = left + width;
      int right = left + width * 2;
      if (mid > count)
        mid = count;
      if (right > count)
        right = count;

      int i = left;
      int j = mid;
      int k = left;
      while (i < mid && j < right) {
        if (graph_block_event_less_or_equal(&src[i], &src[j])) {
          dst[k++] = src[i++];
        } else {
          dst[k++] = src[j++];
        }
      }
      while (i < mid)
        dst[k++] = src[i++];
      while (j < right)
        dst[k++] = src[j++];
    }

    GraphBlockEvent *tmp = src;
    src = dst;
    dst = tmp;
    src_is_events = !src_is_events;
  }

  if (!src_is_events) {
    memcpy(events, src, (size_t)count * sizeof(GraphBlockEvent));
  }
}

static bool block_event_target_is_valid(LiveGraph *lg,
                                        const GraphBlockEvent *event) {
  int node_id = (int)event->logical_id;
  if (node_id < 0 || node_id >= lg->node_count)
    return false;
  RTNode *node = &lg->nodes[node_id];
  if (!node->state || node->logical_id != event->logical_id)
    return false;
  return true;
}

uint64_t graph_control_submission_failures(const LiveGraph *lg) {
  return lg ? atomic_load_explicit(&lg->control_submission_failures,
                                   memory_order_acquire) : 0;
}

uint64_t graph_edit_delivery_failures(const LiveGraph *lg) {
  return lg ? atomic_load_explicit(&lg->graph_edit_delivery_failures,
                                   memory_order_acquire) : 0;
}

uint64_t graph_block_event_delivery_failures(const LiveGraph *lg) {
  return lg ? atomic_load_explicit(&lg->block_event_delivery_failures,
                                   memory_order_acquire) : 0;
}

static int drain_block_events_for_callback(LiveGraph *lg, int nframes) {
  if (!lg || !lg->block_events || !lg->block_event_scratch ||
      !lg->block_event_sort_scratch) {
    return 0;
  }

  int count = 0;
  GraphBlockEvent event;
  while (block_events_pop(lg->block_events, &event)) {
    if (event.aux_count > GBE_AUX_CAP)
      event.aux_count = GBE_AUX_CAP;
    if (event.frame_offset >= (uint32_t)nframes) {
      atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
      uint64_t dropped = atomic_fetch_add_explicit(
                             &g_block_event_drop_invalid_count, 1,
                             memory_order_acq_rel) +
                         1;
      if (dropped <= 16 || (dropped % 128u) == 0) {
        fprintf(stderr,
                "[audiograph] dropped out-of-callback block event logical=%llu frame=%u nframes=%d drops=%llu\n",
                (unsigned long long)event.logical_id, event.frame_offset,
                nframes, (unsigned long long)dropped);
      }
      continue;
    }
    if (!block_event_target_is_valid(lg, &event)) {
      atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
      uint64_t dropped = atomic_fetch_add_explicit(
                             &g_block_event_drop_stale_count, 1,
                             memory_order_acq_rel) +
                         1;
      if (dropped <= 16 || (dropped % 128u) == 0) {
        fprintf(stderr,
                "[audiograph] dropped stale block event logical=%llu frame=%u kind=%u drops=%llu\n",
                (unsigned long long)event.logical_id, event.frame_offset,
                event.kind, (unsigned long long)dropped);
      }
      continue;
    }

    RTNode *node = &lg->nodes[(int)event.logical_id];
    if (!node->vtable.schedule_event) {
      atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
      uint64_t dropped = atomic_fetch_add_explicit(
                             &g_block_event_drop_unsupported_count, 1,
                             memory_order_acq_rel) +
                         1;
      if (dropped <= 16 || (dropped % 128u) == 0) {
        fprintf(stderr,
                "[audiograph] dropped unsupported block event logical=%llu frame=%u kind=%u drops=%llu\n",
                (unsigned long long)event.logical_id, event.frame_offset,
                event.kind, (unsigned long long)dropped);
      }
      continue;
    }

    if (count >= lg->block_event_scratch_capacity) {
      atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
      uint64_t dropped = atomic_fetch_add_explicit(
                             &g_block_event_drop_invalid_count, 1,
                             memory_order_acq_rel) +
                         1;
      if (dropped <= 16 || (dropped % 128u) == 0) {
        fprintf(stderr,
                "[audiograph] dropped block event scratch overflow logical=%llu frame=%u kind=%u drops=%llu\n",
                (unsigned long long)event.logical_id, event.frame_offset,
                event.kind, (unsigned long long)dropped);
      }
      continue;
    }

    lg->block_event_scratch[count++] = event;
  }

  stable_sort_block_events(lg->block_event_scratch, lg->block_event_sort_scratch,
                           count);
  lg->block_event_scratch_count = count;
  return count;
}

static void begin_event_slice_for_nodes(LiveGraph *lg, uint64_t block_serial,
                                        int slice_start,
                                        int slice_nframes) {
  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    if (deleted || !node->state || !node->vtable.begin_event_slice)
      continue;
    if (lg->sched.is_orphaned && lg->sched.is_orphaned[i])
      continue;
    node->vtable.begin_event_slice(node->state, block_serial, slice_start,
                                   slice_nframes);
  }
}

static int deliver_block_events_for_slice(LiveGraph *lg, int start_index,
                                          int slice_start,
                                          int slice_nframes) {
  int slice_end = slice_start + slice_nframes;
  int index = start_index;
  while (index < lg->block_event_scratch_count &&
         (int)lg->block_event_scratch[index].frame_offset < slice_start) {
    index++;
  }

  while (index < lg->block_event_scratch_count) {
    GraphBlockEvent event = lg->block_event_scratch[index];
    if ((int)event.frame_offset >= slice_end)
      break;

    int node_id = (int)event.logical_id;
    if (node_id >= 0 && node_id < lg->node_count) {
      RTNode *node = &lg->nodes[node_id];
      if (node->state && node->logical_id == event.logical_id &&
          node->vtable.schedule_event) {
        event.frame_offset -= (uint32_t)slice_start;
        bool accepted = node->vtable.schedule_event(node->state, &event);
        if (accepted) {
          atomic_fetch_add_explicit(&g_block_event_apply_count, 1,
                                    memory_order_acq_rel);
        } else {
          atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
          uint64_t rejected = atomic_fetch_add_explicit(
                                  &g_block_event_schedule_reject_count, 1,
                                  memory_order_acq_rel) +
                              1;
          if (rejected <= 16 || (rejected % 128u) == 0) {
            fprintf(stderr,
                    "[audiograph] node rejected block event logical=%llu local_frame=%u kind=%u drops=%llu\n",
                    (unsigned long long)event.logical_id, event.frame_offset,
                    event.kind, (unsigned long long)rejected);
          }
        }
      } else {
        atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
      }
    } else {
      atomic_fetch_add_explicit(&lg->block_event_delivery_failures, 1, memory_order_relaxed);
    }
    index++;
  }
  return index;
}

// ===================== Block Processing =====================

// Legacy bind_and_run function removed - using port-based bind_and_run_live
// only

// The high bit prevents new references while existing workers leave. Keeping
// this gate in the engine lets a late worker reject a closed session without
// dereferencing a graph that the render owner may already have destroyed.
#define SESSION_CLOSED (UINT32_C(1) << 31)

static bool acquire_work_session(void) {
  uint32_t users = atomic_load_explicit(&g_engine.sessionUsers, memory_order_relaxed);
  while (!(users & SESSION_CLOSED)) {
    if (atomic_compare_exchange_weak_explicit(&g_engine.sessionUsers, &users, users + 1,
                                              memory_order_acquire, memory_order_relaxed))
      return true;
  }
  return false;
}

static void release_work_session(void) {
  // No graph access is permitted after releasing this reference.
  atomic_fetch_sub_explicit(&g_engine.sessionUsers, 1, memory_order_release);
}

// Ends the block's session without waiting for the workers to leave it. Every
// job is done by now, so a worker still holding a reference only has its
// epilogue left: it reads this graph's jobsInFlight, ready queue, source
// count and source cursor, then releases. A worker asleep in the queue's timed wait needs a kernel wake to
// get that far (tens of microseconds), which the block's deadline should not
// pay for. The wait moves to engine_drain_work_session(), which must run
// before anything that reuses or frees those two things.
static void close_work_session(LiveGraph *lg) {
  atomic_fetch_or_explicit(&g_engine.sessionUsers, SESSION_CLOSED, memory_order_acq_rel);
  rq_finish(lg->sched.readyQueue);
}

// Wait for the last block's workers to release the session. Called at the
// start of the next block and before the pool is stopped. Normally a no-op:
// the workers left long before. Render thread only: it owns workSession.
void engine_drain_work_session(void) {
  if (!atomic_load_explicit(&g_engine.workSession, memory_order_acquire))
    return;
  // Acquire the final reference release before any reset, edit, or reclamation.
  while (atomic_load_explicit(&g_engine.sessionUsers, memory_order_acquire) != SESSION_CLOSED)
    cpu_relax();
  atomic_store_explicit(&g_engine.workSession, NULL, memory_order_release);
}

// For destroy_live_graph, which may run on a control thread while the render
// thread is busy with a different graph. Only waits while `lg` is still the
// published session, and only clears the session if it still is: an
// unconditional store here could erase a session the render thread opened in
// the meantime. If the render thread has moved on, its own drain already
// waited for lg's workers.
void engine_drain_work_session_for(LiveGraph *lg) {
  for (;;) {
    LiveGraph *current =
        atomic_load_explicit(&g_engine.workSession, memory_order_acquire);
    if (current != lg || !lg)
      return;
    if (atomic_load_explicit(&g_engine.sessionUsers, memory_order_acquire) ==
        SESSION_CLOSED) {
      (void)atomic_compare_exchange_strong_explicit(
          &g_engine.workSession, &current, NULL, memory_order_release,
          memory_order_relaxed);
      return;
    }
    cpu_relax();
  }
}

static void wait_for_block_start_or_shutdown(int worker_index, int workgroup_version) {
  pthread_mutex_lock(&g_engine.sess_mtx);
  for (;;) {
    if (!atomic_load_explicit(&g_engine.runFlag, memory_order_acquire))
      break;
    // Also wake if workgroup join is pending
    if (atomic_load_explicit(&g_engine.oswg_version, memory_order_acquire) != workgroup_version)
      break;
    // Only inspect engine-owned state here: no graph reference is held yet.
    if (!(atomic_load_explicit(&g_engine.sessionUsers, memory_order_acquire) & SESSION_CLOSED) &&
        worker_index < atomic_load_explicit(&g_engine.activeWorkerLimit, memory_order_acquire))
      break;
    pthread_cond_wait(&g_engine.sess_cv, &g_engine.sess_mtx);
  }
  pthread_mutex_unlock(&g_engine.sess_mtx);
}

#ifdef __linux__
// Shared SCHED_FIFO promotion for the graph workers and the audio callback
// thread that drives them. `priority_boost` is added to the configured base
// priority before clamping to the platform range: workers use 0, the callback
// thread uses +1 so the thread that publishes each block (and helps drain the
// graph in process_next_block) is never preempted by its own helpers.
// Returns true only when direct promotion was permission-denied and the
// caller should ask the Rust RealtimeKit helper for SCHED_RR instead.
static bool promote_current_linux_thread_to_fifo(int priority_boost,
                                                 const char *role,
                                                 int *requested_priority) {
  if (!atomic_load_explicit(&g_engine.rt_scheduling, memory_order_acquire)) {
    return false;
  }

  int min_priority = sched_get_priority_min(SCHED_FIFO);
  int max_priority = sched_get_priority_max(SCHED_FIFO);
  if (min_priority < 0 || max_priority < 0) {
    int err = errno;
    fprintf(stderr,
            "[audiograph] WARN: cannot query SCHED_FIFO priority range: %s "
            "(%s remains normal priority)\n",
            strerror(err), role);
    return false;
  }

  int requested =
      atomic_load_explicit(&g_engine.rt_priority, memory_order_acquire) +
      priority_boost;
  int priority = requested;
  if (priority < min_priority)
    priority = min_priority;
  if (priority > max_priority)
    priority = max_priority;

  struct sched_param policy = {.sched_priority = priority};
  *requested_priority = priority;
  int rc = pthread_setschedparam(pthread_self(), SCHED_FIFO, &policy);
  if (rc != 0) {
    if (rc == EPERM || rc == EACCES) {
      return true;
    } else {
      fprintf(stderr,
              "[audiograph] WARN: pthread_setschedparam(SCHED_FIFO, %d) "
              "failed: %s (%s remains normal priority)\n",
              priority, strerror(rc), role);
    }
    return false;
  }

  if (atomic_load_explicit(&g_engine.rt_log, memory_order_relaxed)) {
    fprintf(stderr,
            "[audiograph] %s %p set SCHED_FIFO priority %d%s\n",
            role, (void *)pthread_self(), priority,
            priority == requested ? "" : " (clamped to platform range)");
  }
  return false;
}

static void read_current_linux_scheduling(int *policy, int *priority,
                                          const char *role) {
  struct sched_param param = {.sched_priority = 0};
  int observed_policy = SCHED_OTHER;
  int rc = pthread_getschedparam(pthread_self(), &observed_policy, &param);
  if (rc != 0) {
    fprintf(stderr,
            "[audiograph] WARN: cannot read achieved scheduling for %s: %s\n",
            role, strerror(rc));
    *policy = ENGINE_SCHED_POLICY_UNKNOWN;
    *priority = 0;
    return;
  }
  *policy = base_linux_scheduling_policy(observed_policy);
  *priority = param.sched_priority;
}

void engine_set_rtkit_hooks(EngineRtKitWorkerHook worker_hook,
                            EngineRtKitCallbackHook callback_hook) {
  // Registered by the control thread before workers or the callback can run.
  g_rtkit_worker_hook = worker_hook;
  g_rtkit_callback_hook = callback_hook;
}

static void warn_realtime_unavailable_without_host(void) {
  int expected = 0;
  if (atomic_compare_exchange_strong_explicit(
          &g_rt_permission_warning_logged, &expected, 1, memory_order_acq_rel,
          memory_order_relaxed)) {
    fprintf(stderr,
            "[audiograph] WARN: direct SCHED_FIFO promotion was denied and "
            "no host RealtimeKit fallback is registered; audio continues at "
            "normal priority\n");
  }
}

void engine_record_rtkit_callback_result(pid_t tid) {
  struct sched_param param = {.sched_priority = 0};
  int policy = sched_getscheduler(tid);
  if (policy < 0 || sched_getparam(tid, &param) != 0) {
    policy = ENGINE_SCHED_POLICY_UNKNOWN;
    param.sched_priority = 0;
  } else {
    policy = base_linux_scheduling_policy(policy);
  }
  atomic_store_explicit(&g_engine.callbackPolicy, policy, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPriority, param.sched_priority,
                        memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackReported, 1, memory_order_release);
}

static void promote_linux_worker_to_realtime(void) {
  int requested_priority = 0;
  if (promote_current_linux_thread_to_fifo(0, "worker", &requested_priority)) {
    pid_t tid = (pid_t)syscall(SYS_gettid);
    if (g_rtkit_worker_hook)
      (void)g_rtkit_worker_hook(tid, requested_priority);
    else
      warn_realtime_unavailable_without_host();
  }
}
#endif

void engine_promote_current_thread_rt(void) {
#ifdef __linux__
  // cpal's ALSA backend spawns the callback thread with default scheduling
  // and no thread-spawn hook, so the callback promotes itself on first entry.
  // Without this the workers run SCHED_FIFO while the thread that drives the
  // block stays SCHED_OTHER — priority inversion in the audio path.
  int requested_priority = 0;
  bool rtkit_needed = promote_current_linux_thread_to_fifo(
      1, "audio callback thread", &requested_priority);
  if (rtkit_needed) {
    pid_t tid = (pid_t)syscall(SYS_gettid);
    if (g_rtkit_callback_hook) {
      // Mark the result pending BEFORE handing the TID to the helper. This
      // thread is still SCHED_OTHER here, so it can be preempted between the
      // hook call and any later store for longer than the helper's poll plus
      // D-Bus round trip; a store after the hook could then clobber the
      // helper's recorded result into a permanently-pending status.
      atomic_store_explicit(&g_engine.callbackReported, 0,
                            memory_order_release);
      if (g_rtkit_callback_hook(tid, requested_priority))
        return;
    } else {
      warn_realtime_unavailable_without_host();
    }
  }
  int policy = ENGINE_SCHED_POLICY_UNKNOWN;
  int priority = 0;
  read_current_linux_scheduling(&policy, &priority, "audio callback thread");
  atomic_store_explicit(&g_engine.callbackPolicy, policy, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPriority, priority,
                        memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackReported, 1, memory_order_release);
#endif
  // On Apple this is deliberately a no-op: CoreAudio already delivers the
  // callback on a THREAD_TIME_CONSTRAINT_POLICY realtime thread.
}

// Recursive DSP state decays into the subnormal float range during silence,
// and x86 resolves subnormal operands in microcode at a 50-150 cycle penalty
// per op — a silent graph becomes more expensive than a loud one. FTZ/DAZ are
// per-thread MXCSR state, so every thread that executes graph nodes must set
// them; the Rust audio callback applies the same mode to itself on first
// entry. AArch64 handles subnormals at full speed and is left unchanged.
static void flush_denormals_to_zero(void) {
#if defined(__x86_64__) || defined(__i386__)
  _MM_SET_FLUSH_ZERO_MODE(_MM_FLUSH_ZERO_ON);
  _MM_SET_DENORMALS_ZERO_MODE(_MM_DENORMALS_ZERO_ON);
#endif
}

#ifdef AUDIOGRAPH_RTSAN
// ABI supplied by the pinned, development-only RealtimeSanitizer runtime.
extern void __rtsan_realtime_enter(void);
extern void __rtsan_realtime_exit(void);
static _Atomic bool g_rtsan_enabled = true;

void audiograph_rtsan_set_enabled(int enabled) {
  atomic_store_explicit(&g_rtsan_enabled, enabled != 0, memory_order_release);
}

int audiograph_rtsan_enabled(void) {
  return atomic_load_explicit(&g_rtsan_enabled, memory_order_acquire);
}

static void refresh_worker_rtsan_scope(bool *active) {
  bool enabled = audiograph_rtsan_enabled();
  if (*active == enabled)
    return;
  if (enabled)
    __rtsan_realtime_enter();
  else
    __rtsan_realtime_exit();
  *active = enabled;
}
#endif

#ifdef AUDIOGRAPH_RUST_HEAP_AUDIT
extern void eseq_rust_audio_heap_worker_enter(void);
extern void eseq_rust_audio_heap_worker_exit(void);
#endif

static void *worker_main(void *arg) {
#ifdef AUDIOGRAPH_RUST_HEAP_AUDIT
  eseq_rust_audio_heap_worker_enter();
#endif
#ifdef AUDIOGRAPH_RTSAN
  bool rtsan_active = false;
  refresh_worker_rtsan_scope(&rtsan_active);
#endif
  intptr_t worker_slot = (intptr_t)arg;
  int worker_index = (int)worker_slot - 1;
  flush_denormals_to_zero();
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS || defined(AUDIOGRAPH_EXPERIMENTS)
  g_current_execution_slot = (int)worker_slot;
#endif
  // Elevate worker scheduling before it begins participating in graph work.
#ifdef __linux__
  promote_linux_worker_to_realtime();
  int policy = ENGINE_SCHED_POLICY_UNKNOWN;
  int priority = 0;
  read_current_linux_scheduling(&policy, &priority, "worker");
  atomic_store_explicit(&g_engine.workerPolicies[worker_index], policy,
                        memory_order_relaxed);
  atomic_store_explicit(&g_engine.workerPriorities[worker_index], priority,
                        memory_order_relaxed);
#endif
#ifdef HAVE_OS_WORKGROUP
  os_workgroup_t oswg = NULL;
  os_workgroup_join_token_s oswg_token;  // Stack-allocated token struct (not pointer)
  memset(&oswg_token, 0, sizeof(oswg_token));
  bool oswg_joined = false;
  // Snapshot before the startup acknowledgement. A restarted pool must not
  // acknowledge a workgroup change completed by the previous pool; the host
  // publishes new changes after engine_start_workers returns.
  int oswg_local_version = atomic_load_explicit(&g_engine.oswg_version, memory_order_acquire);
#endif
  // Starting workers is synchronous with respect to this initialization point,
  // so the host can truthfully report the achieved policy before continuing.
  pthread_mutex_lock(&g_engine.workerStartupMtx);
  atomic_fetch_add_explicit(&g_engine.workerStartupCount, 1,
                            memory_order_release);
  pthread_cond_broadcast(&g_engine.workerStartupCv);
  pthread_mutex_unlock(&g_engine.workerStartupMtx);
#ifdef __APPLE__
#ifdef QOS_CLASS_USER_INTERACTIVE
  (void)pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
#endif
#endif

#ifdef HAVE_MACH_RT
  // Optionally promote to Mach time-constraint scheduling
  if (atomic_load_explicit(&g_engine.rt_scheduling, memory_order_acquire)) {
    // Compute period from engine config
    double sr =
        (g_engine.sampleRate > 0) ? (double)g_engine.sampleRate : 48000.0;
    double bs = (g_engine.blockSize > 0) ? (double)g_engine.blockSize : 512.0;
    double period_ns_d = (bs / sr) * 1e9; // block duration in ns
    uint64_t period_ns = (uint64_t)(period_ns_d + 0.5);
    // Budget ~75% of period, constraint = period
    uint64_t comp_ns = (period_ns * 3) / 4;
    uint64_t cons_ns = period_ns;

    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    uint64_t period_abs = (period_ns * tb.denom) / tb.numer;
    uint64_t comp_abs = (comp_ns * tb.denom) / tb.numer;
    uint64_t cons_abs = (cons_ns * tb.denom) / tb.numer;

    thread_time_constraint_policy_data_t pol;
    pol.period = (uint32_t)period_abs;
    pol.computation = (uint32_t)comp_abs;
    pol.constraint = (uint32_t)cons_abs;
    pol.preemptible = TRUE;

    kern_return_t kr = thread_policy_set(
        mach_thread_self(), THREAD_TIME_CONSTRAINT_POLICY,
        (thread_policy_t)&pol, THREAD_TIME_CONSTRAINT_POLICY_COUNT);
    if (kr != KERN_SUCCESS) {
      fprintf(stderr,
              "[audiograph] WARN: thread_policy_set RT failed (kr=%d)\n", kr);
    } else if (atomic_load_explicit(&g_engine.rt_log, memory_order_relaxed)) {
      fprintf(stderr,
              "[audiograph] worker %p set Mach RT TC (period=%.2f ms)\n",
              (void *)pthread_self(), period_ns_d / 1e6);
    }
  }
#endif

  for (;;) {
#ifdef AUDIOGRAPH_RTSAN
    refresh_worker_rtsan_scope(&rtsan_active);
#endif
    if (!atomic_load_explicit(&g_engine.runFlag, memory_order_acquire))
      break;

    // Park until a block is published
#ifdef HAVE_OS_WORKGROUP
    wait_for_block_start_or_shutdown(worker_index, oswg_local_version);
#else
    wait_for_block_start_or_shutdown(worker_index, 0);
#endif
#ifdef AUDIOGRAPH_RTSAN
    refresh_worker_rtsan_scope(&rtsan_active);
#endif
    if (!atomic_load_explicit(&g_engine.runFlag, memory_order_acquire))
      break;

    // Handle OS workgroup joining/re-joining when version changes
    // This allows workers to switch workgroups without being recreated
#ifdef HAVE_OS_WORKGROUP
    int global_version = atomic_load_explicit(&g_engine.oswg_version, memory_order_acquire);
    if (global_version != oswg_local_version) {
      // Version changed - need to leave old workgroup and join new one
      // IMPORTANT: We must leave using our saved oswg pointer and token,
      // not the global one (which may have changed or been freed)
      if (oswg_joined) {
        // We have a valid join - leave using our saved references
        os_workgroup_leave(oswg, &oswg_token);
        oswg_joined = false;
        oswg = NULL;
        memset(&oswg_token, 0, sizeof(oswg_token));
      }

      // Update local version before attempting join
      oswg_local_version = global_version;

      void *w = atomic_load_explicit(&g_engine.oswg, memory_order_acquire);
      int join_error = 0;
      if (w) {
        oswg = (os_workgroup_t)w;
        join_error = os_workgroup_join(oswg, &oswg_token);
        oswg_joined = (join_error == 0);
        if (!oswg_joined) {
          oswg = NULL;  // Don't keep stale pointer on failure
        }
      }
      atomic_store_explicit(&g_engine.workerWorkgroupErrors[worker_index],
                            join_error, memory_order_relaxed);
      // Decrement remaining counter; last worker clears the pending flag
      int remaining = atomic_fetch_sub_explicit(&g_engine.oswg_join_remaining, 1,
                                                memory_order_acq_rel) - 1;
      if (remaining == 0) {
        atomic_store_explicit(&g_engine.oswg_join_pending, 0, memory_order_release);
      }
    }
#endif

    if (!acquire_work_session())
      continue;
    LiveGraph *lg = atomic_load_explicit(&g_engine.workSession, memory_order_relaxed);
    assert(lg != NULL);

    int active_limit = atomic_load_explicit(&g_engine.activeWorkerLimit, memory_order_relaxed);
    if (worker_index >= active_limit) {
      release_work_session();
      continue;
    }
    graph_profile_worker_join((int)worker_slot);

    int src_next = 0, src_end = 0; // this worker's claim on the source list
    // The reference protects all graph accesses, including the queue wait and
    // the last job's bookkeeping. Inactive workers stay parked on sess_cv.
    for (;;) {
      if (!atomic_load_explicit(&g_engine.runFlag, memory_order_acquire) ||
          (atomic_load_explicit(&g_engine.sessionUsers, memory_order_relaxed) & SESSION_CLOSED) ||
          atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire) <= 0)
        break;

      int32_t nid;

      // Modest spin to catch bursts without kernel call, then short timed wait.
      // (A longer spin before the first park was measured: no effect on block
      // time at 1024 or 4096 polls.)
      // Ready nodes before fresh sources: a ready node is further along a
      // chain than any source, and sources are handed out most-urgent first.
#if AUDIOGRAPH_CRITICAL_PATH_FIRST
      // Sources this thread already claimed come first of all: nobody else
      // can run them.
      bool got = (src_next < src_end &&
                  next_source_node(lg, &src_next, &src_end, &nid)) ||
                 rq_try_pop(lg->sched.readyQueue, &nid) ||
                 next_source_node(lg, &src_next, &src_end, &nid);
#else
      bool got = next_source_node(lg, &src_next, &src_end, &nid);
#endif
      for (int s = 0; !got && s < AUDIOGRAPH_WORKER_EMPTY_SPINS; s++) {
        if ((got = rq_try_pop(lg->sched.readyQueue, &nid)))
          break;
        cpu_relax(); // brief pause
      }
      if (!got) {
        rq_wait_for_work(lg->sched.readyQueue, AUDIOGRAPH_WORKER_WAIT_TIMEOUT_US);
        continue;
      }

      // Validate job ID to avoid crashes if queue is corrupted under load
      if (nid < 0 || nid >= lg->node_count) {
        fprintf(stderr,
                "[audiograph] WARN: invalid job id %d (node_count=%d)\n", nid,
                lg->node_count);
        continue;
      }

      int nf =
          atomic_load_explicit(&g_engine.sessionFrames, memory_order_acquire);
      if (nf <= 0 || nf > lg->block_size) {
        nf = lg->block_size; // Clamp to graph's internal block size for safety
      }
      if (try_execute_ready_node(lg, nid, nf)) {
#ifdef __linux__
        // Check after every node: DSP costs vary enough that an operation-count
        // interval cannot safely bound uninterrupted realtime CPU usage.
        checkpoint_rtkit_cpu_budget(policy);
#endif
      }
    }

    release_work_session();
    // Loop back: will go to sleep on sess_cv until next block
  }

  // Thread exiting: leave workgroup if still joined
#ifdef HAVE_OS_WORKGROUP
  if (oswg_joined && oswg) {
    os_workgroup_leave(oswg, &oswg_token);
    oswg_joined = false;
  }
#endif

#ifdef AUDIOGRAPH_RTSAN
  if (rtsan_active)
    __rtsan_realtime_exit();
#endif
#ifdef AUDIOGRAPH_RUST_HEAP_AUDIT
  eseq_rust_audio_heap_worker_exit();
#endif
  return NULL;
}

// ===================== Worker Pool Management =====================

void engine_start_workers(int workers) {
  if (workers < 0)
    workers = 0;
  g_engine.workerCount = 0;
  g_engine.threads = (pthread_t *)calloc((size_t)workers, sizeof(pthread_t));
  g_engine.workerPolicies =
      (_Atomic int *)calloc((size_t)workers, sizeof(_Atomic int));
  g_engine.workerPriorities =
      (_Atomic int *)calloc((size_t)workers, sizeof(_Atomic int));
  g_engine.workerWorkgroupErrors =
      (_Atomic int *)calloc((size_t)workers, sizeof(_Atomic int));
  if (workers > 0 && (!g_engine.threads || !g_engine.workerPolicies ||
                      !g_engine.workerPriorities || !g_engine.workerWorkgroupErrors)) {
    fprintf(stderr,
            "[audiograph] WARN: cannot allocate worker pool for %d workers\n",
            workers);
    free(g_engine.threads);
    free(g_engine.workerPolicies);
    free(g_engine.workerPriorities);
    free(g_engine.workerWorkgroupErrors);
    g_engine.threads = NULL;
    g_engine.workerPolicies = NULL;
    g_engine.workerPriorities = NULL;
    g_engine.workerWorkgroupErrors = NULL;
    workers = 0;
  }
  for (int i = 0; i < workers; i++) {
    atomic_init(&g_engine.workerPolicies[i], ENGINE_SCHED_POLICY_UNKNOWN);
    atomic_init(&g_engine.workerPriorities[i], 0);
    atomic_init(&g_engine.workerWorkgroupErrors[i], 0);
  }
  atomic_store_explicit(&g_engine.workerStartupCount, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPolicy, ENGINE_SCHED_POLICY_UNKNOWN,
                        memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackPriority, 0, memory_order_relaxed);
  atomic_store_explicit(&g_engine.callbackReported, 0, memory_order_relaxed);

  // Initialize mutexes and condition variables before any worker can signal.
  pthread_mutex_init(&g_engine.sess_mtx, NULL);
  pthread_cond_init(&g_engine.sess_cv, NULL);
  pthread_mutex_init(&g_engine.workerStartupMtx, NULL);
  pthread_cond_init(&g_engine.workerStartupCv, NULL);

  atomic_store_explicit(&g_engine.workSession, NULL, memory_order_relaxed);
  atomic_store_explicit(&g_engine.sessionUsers, SESSION_CLOSED, memory_order_relaxed);
  atomic_store(&g_engine.runFlag, 1);
  for (int i = 0; i < workers; i++) {
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    // Hint a high QoS class on Apple platforms; no-ops elsewhere.
#ifdef __APPLE__
#ifdef QOS_CLASS_USER_INTERACTIVE
    (void)pthread_attr_set_qos_class_np(&attr, QOS_CLASS_USER_INTERACTIVE, 0);
#endif
#endif
    int rc = pthread_create(&g_engine.threads[i], &attr, worker_main,
                            (void *)(intptr_t)(i + 1));
    pthread_attr_destroy(&attr);
    if (rc != 0) {
      fprintf(stderr, "[audiograph] WARN: cannot start worker %d: %s\n", i,
              strerror(rc));
      break;
    }
    g_engine.workerCount++;
  }

  pthread_mutex_lock(&g_engine.workerStartupMtx);
  while (atomic_load_explicit(&g_engine.workerStartupCount,
                              memory_order_acquire) < g_engine.workerCount) {
    pthread_cond_wait(&g_engine.workerStartupCv, &g_engine.workerStartupMtx);
  }
  pthread_mutex_unlock(&g_engine.workerStartupMtx);
  graph_profile_start_recorder();
}

void engine_set_os_workgroup(void *oswg_ptr) {
#ifdef HAVE_OS_WORKGROUP
  pthread_mutex_lock(&workgroup_control_mutex);
  void *previous = atomic_load_explicit(&g_engine.oswg, memory_order_acquire);
  if (previous != oswg_ptr) {
    // The engine, not the host, owns this reference until all helpers have
    // acknowledged departure. Never turn a slow worker into a use-after-free.
    if (oswg_ptr) os_retain(oswg_ptr);
    atomic_store_explicit(&g_engine.oswg, oswg_ptr, memory_order_release);
    atomic_store_explicit(&g_engine.oswg_join_remaining, g_engine.workerCount,
                          memory_order_relaxed);
    atomic_store_explicit(&g_engine.oswg_join_pending, g_engine.workerCount > 0,
                          memory_order_relaxed);
    atomic_fetch_add_explicit(&g_engine.oswg_version, 1, memory_order_release);
    if (g_engine.workerCount > 0) {
      pthread_mutex_lock(&g_engine.sess_mtx);
      pthread_cond_broadcast(&g_engine.sess_cv);
      pthread_mutex_unlock(&g_engine.sess_mtx);
      // Control-thread wait, just like joining the worker pool at shutdown.
      // The workers only store atomics; no logging or control mutex on them.
      while (atomic_load_explicit(&g_engine.oswg_join_pending, memory_order_acquire))
        usleep(100);
    }
    if (previous) os_release(previous);
  }
  pthread_mutex_unlock(&workgroup_control_mutex);
#else
  (void)oswg_ptr;
#endif
}

void engine_clear_os_workgroup(void) {
  engine_set_os_workgroup(NULL);
}

void engine_release_os_workgroup(void *oswg) {
#ifdef HAVE_OS_WORKGROUP
  if (oswg) os_release(oswg);
#else
  (void)oswg;
#endif
}

void engine_get_workgroup_status(EngineWorkgroupStatus *status) {
  memset(status, 0, sizeof(*status));
  pthread_mutex_lock(&workgroup_control_mutex);
  status->worker_count = g_engine.workerCount;
#ifdef HAVE_OS_WORKGROUP
  status->supported = 1;
  status->assigned = atomic_load_explicit(&g_engine.oswg, memory_order_acquire) != NULL;
  status->generation = atomic_load_explicit(&g_engine.oswg_version, memory_order_acquire);
  status->pending_workers = atomic_load_explicit(&g_engine.oswg_join_remaining, memory_order_acquire);
  if (status->assigned) {
    for (int i = 0; i < g_engine.workerCount; ++i) {
      int error = atomic_load_explicit(&g_engine.workerWorkgroupErrors[i], memory_order_relaxed);
      if (error) {
        status->failed_workers++;
        if (!status->first_error) status->first_error = error;
      } else {
        status->joined_workers++;
      }
    }
  }
#endif
  pthread_mutex_unlock(&workgroup_control_mutex);
}

void engine_enable_rt_logging(int enable) {
  atomic_store_explicit(&g_engine.rt_log, enable ? 1 : 0, memory_order_release);
}

void engine_enable_graph_logging(int enable) {
  atomic_store_explicit(&g_engine.graph_log, enable ? 1 : 0, memory_order_release);
}

void engine_enable_rt_scheduling(int enable) {
  atomic_store_explicit(&g_engine.rt_scheduling, enable ? 1 : 0,
                        memory_order_release);
}

void engine_set_rt_priority(int priority) {
  atomic_store_explicit(&g_engine.rt_priority, priority, memory_order_release);
}

void engine_get_rt_status(EngineRtStatus *status) {
  if (!status)
    return;

  status->worker_count = g_engine.workerCount;
  status->workers_reported = atomic_load_explicit(&g_engine.workerStartupCount,
                                                  memory_order_acquire);
  status->worker_policy = ENGINE_SCHED_POLICY_UNKNOWN;
  status->worker_priority = 0;
  for (int i = 0; i < status->workers_reported && i < g_engine.workerCount; i++) {
    int policy = atomic_load_explicit(&g_engine.workerPolicies[i],
                                      memory_order_relaxed);
    int priority = atomic_load_explicit(&g_engine.workerPriorities[i],
                                        memory_order_relaxed);
    if (i == 0) {
      status->worker_policy = policy;
      status->worker_priority = priority;
    } else {
      if (status->worker_policy != policy)
        status->worker_policy = ENGINE_SCHED_POLICY_MIXED;
      if (status->worker_priority != priority)
        status->worker_priority = ENGINE_SCHED_PRIORITY_MIXED;
    }
  }

  status->callback_reported = atomic_load_explicit(&g_engine.callbackReported,
                                                   memory_order_acquire);
  status->callback_policy = atomic_load_explicit(&g_engine.callbackPolicy,
                                                 memory_order_relaxed);
  status->callback_priority = atomic_load_explicit(&g_engine.callbackPriority,
                                                   memory_order_relaxed);
}

void engine_stop_workers(void) {
  // The host must stop rendering before stopping the pool. Let the last
  // render's workers unregister their queue waits and references.
  engine_drain_work_session();
  assert(atomic_load_explicit(&g_engine.sessionUsers, memory_order_acquire) == SESSION_CLOSED);
  engine_clear_os_workgroup();
  graph_profile_stop_recorder();
  atomic_store(&g_engine.runFlag, 0);

  // All workers are between blocks; only the session wait can remain.
  pthread_mutex_lock(&g_engine.sess_mtx);
  pthread_cond_broadcast(&g_engine.sess_cv);
  pthread_mutex_unlock(&g_engine.sess_mtx);

  for (int i = 0; i < g_engine.workerCount; i++) {
    pthread_join(g_engine.threads[i], NULL);
  }

  // Clean up synchronization primitives
  pthread_mutex_destroy(&g_engine.sess_mtx);
  pthread_cond_destroy(&g_engine.sess_cv);
  pthread_mutex_destroy(&g_engine.workerStartupMtx);
  pthread_cond_destroy(&g_engine.workerStartupCv);

  free(g_engine.threads);
  free(g_engine.workerPolicies);
  free(g_engine.workerPriorities);
  free(g_engine.workerWorkgroupErrors);
  g_engine.threads = NULL;
  g_engine.workerPolicies = NULL;
  g_engine.workerPriorities = NULL;
  g_engine.workerWorkgroupErrors = NULL;
  g_engine.workerCount = 0;
}

// ===================== Live Graph Operations =====================

static inline size_t node_null_output_stride(const LiveGraph *lg) {
  return (size_t)lg->block_size + EDGE_BUFFER_PAD_FLOATS;
}

// Ensure `node` owns at least `ports` private discard buffers. Edit-phase
// only (see node_reserve_unconnected_outputs); the IO-cache rebuild never
// calls it, because that rebuild can run lazily on a render worker
// (bind_and_run_live). Grow-only. Freeing the old run is safe: edits apply
// between blocks, and every caller has invalidated the node's IO cache, so
// the next rebuild repoints cached_outPtrs before any process.
bool node_reserve_null_outputs(LiveGraph *lg, RTNode *node, int ports) {
  if (ports <= node->null_out_capacity)
    return true;
  size_t floats = node_null_output_stride(lg) * (size_t)ports;
  float *buf = alloc_aligned(64, floats * sizeof(float));
  if (!buf)
    return false;
  memset(buf, 0, floats * sizeof(float));
  free(node->null_out);
  node->null_out = buf;
  node->null_out_capacity = ports;
  return true;
}

void node_free_null_outputs(RTNode *node) {
  free(node->null_out);
  node->null_out = NULL;
  node->null_out_capacity = 0;
}

// True when `buf` is a discard buffer (shared or this node's private one),
// i.e. the port is unconnected and nothing downstream hears it.
bool node_output_is_null(const LiveGraph *lg, const RTNode *node,
                         const float *buf) {
  if (buf == lg->scratch_null)
    return true;
  if (!node->null_out)
    return false;
  const float *end =
      node->null_out + node_null_output_stride(lg) * (size_t)node->null_out_capacity;
  return buf >= node->null_out && buf < end;
}

// The one definition of "unconnected" shared by the edit-phase reservation
// and the rebuild that assigns those buffers.
static inline bool output_port_is_connected(const LiveGraph *lg,
                                            const RTNode *node, int port) {
  int eid = node->outEdgeId ? node->outEdgeId[port] : -1;
  return eid >= 0 && eid < lg->edge_capacity && lg->edges[eid].buf;
}

// Reserve one discard buffer per currently-unconnected output of `node`.
// Called wherever an edit invalidates a node's IO cache: update_orphaned_status
// (every add/connect/disconnect/delete/replace/watch edit funnels through it,
// queued or direct) and apply_hot_swap (no topology change, so its rebuild is
// the lazy one on a worker). Sized to the unconnected ports, not nOutputs:
// most ports are routed and already own an edge buffer.
bool node_reserve_unconnected_outputs(LiveGraph *lg, RTNode *node) {
  int count = 0;
  for (int i = 0; i < node->nOutputs; i++)
    if (!output_port_is_connected(lg, node, i))
      count++;
  return node_reserve_null_outputs(lg, node, count);
}

// Rebuild IO cache for a single node (called lazily when cache is invalid)
static void rebuild_node_io_cache(LiveGraph *lg, RTNode *node, int nframes) {
  (void)nframes;  // Currently unused but might be needed later

  // Reallocate cached pointer arrays if size changed
  // This handles cases where SUM nodes grow their input count
  if (node->nInputs > 0) {
    if (node->cached_inPtrs && !using_inline_in_cache(node)) {
      free(node->cached_inPtrs);
    }
    if (node->nInputs <= MAX_IO) {
      node->cached_inPtrs = (float **)node->cached_inInline;
    } else {
      node->cached_inPtrs = malloc(node->nInputs * sizeof(float *));
    }
  }
  if (node->nOutputs > 0) {
    if (node->cached_outPtrs && !using_inline_out_cache(node)) {
      free(node->cached_outPtrs);
    }
    if (node->nOutputs <= MAX_IO) {
      node->cached_outPtrs = (float **)node->cached_outInline;
    } else {
      node->cached_outPtrs = malloc(node->nOutputs * sizeof(float *));
    }
  }

  // Resolve input pointers
  if (node->cached_inPtrs) {
    for (int i = 0; i < node->nInputs; i++) {
      int eid = node->inEdgeId ? node->inEdgeId[i] : -1;
      if (eid >= 0 && eid < lg->edge_capacity && lg->edges[eid].buf) {
        node->cached_inPtrs[i] = lg->edges[eid].buf;
      } else {
        node->cached_inPtrs[i] = lg->silence_buf;
      }
    }
  }

  // Resolve output pointers. Each unconnected port writes its own private
  // discard buffer (reserved in the edit phase, never allocated here): a
  // shared one would let a node's later unconnected port overwrite an earlier
  // one within the same process call, and other workers write it
  // concurrently, so a host reading an unrouted channel back after process
  // (DGen probes / @amp) would see someone else's data. Unconnected ports
  // take runs in port order; any past the reservation (only if its
  // allocation failed) fall back to the shared scratch.
  if (node->cached_outPtrs) {
    size_t stride = node_null_output_stride(lg);
    int next_null = 0;
    for (int i = 0; i < node->nOutputs; i++) {
      if (output_port_is_connected(lg, node, i)) {
        node->cached_outPtrs[i] = lg->edges[node->outEdgeId[i]].buf;
      } else if (next_null < node->null_out_capacity) {
        node->cached_outPtrs[i] = node->null_out + stride * (size_t)next_null++;
      } else {
        node->cached_outPtrs[i] = lg->scratch_null;
      }
    }
  }

  node->io_cache_valid = true;
  // Unique across all nodes, so state copied from another node can never
  // claim this node's buffers. Zero means "no generation"; skip it on wrap.
  static _Atomic uint32_t next_io_generation = 1;
  uint32_t generation = atomic_fetch_add_explicit(&next_io_generation, 1, memory_order_relaxed);
  node->io_generation = generation ? generation : atomic_fetch_add_explicit(
      &next_io_generation, 1, memory_order_relaxed);
}

static void rebuild_invalid_io_caches(LiveGraph *lg, int nframes) {
  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    if (deleted)
      continue;
    if (!node->io_cache_valid) {
      rebuild_node_io_cache(lg, node, nframes);
    }
  }
}

static inline float block_abs_peak(const float *buf, int nframes) {
  float peak = 0.0f;
  for (int i = 0; i < nframes; i++) {
    float v = fabsf(buf[i]);
    peak = v > peak ? v : peak;
  }
  // NaN/inf would poison the bit-pattern max ordering.
  return isfinite(peak) ? peak : 0.0f;
}

static inline void meter_accumulate(_Atomic uint32_t *bits, float peak) {
  uint32_t candidate;
  memcpy(&candidate, &peak, sizeof candidate);
  uint32_t current = atomic_load_explicit(bits, memory_order_relaxed);
  // Single writer per slot; the reader only exchanges to zero, so a lost
  // race just carries one block's peak into the next read.
  if (candidate > current)
    atomic_store_explicit(bits, candidate, memory_order_relaxed);
}

// Node output meter (see NodeMeterSlot). The owner check drops writes from a
// node whose slot was released and reclaimed before the clear edit applied.
// Unconnected outputs write a discard buffer nothing downstream hears, so
// they read as silence.
static void record_node_output_meter(LiveGraph *lg, RTNode *node, int nid,
                                     float **outPtrs, int nframes) {
  int slot = node->meter_slot - 1;
  if (slot < 0 || slot >= AP_NODE_METER_CAPACITY || !outPtrs)
    return;
  NodeMeterSlot *meter = &lg->node_meters[slot];
  if (atomic_load_explicit(&meter->node_id, memory_order_relaxed) != nid)
    return;
  const float *left = outPtrs[0];
  const float *right = node->nOutputs > 1 ? outPtrs[1] : left;
  float peak_l = left && !node_output_is_null(lg, node, left)
                     ? block_abs_peak(left, nframes) : 0.0f;
  float peak_r = right == left ? peak_l
                 : right && !node_output_is_null(lg, node, right)
                     ? block_abs_peak(right, nframes) : 0.0f;
  meter_accumulate(&meter->peak_l_bits, peak_l);
  meter_accumulate(&meter->peak_r_bits, peak_r);
  atomic_fetch_add_explicit(&meter->blocks, 1, memory_order_relaxed);
}

void bind_and_run_live(LiveGraph *lg, int nid, int nframes) {
  RTNode *node = &lg->nodes[nid];

  // treat deleted nodes as: no process fn AND no ports
  if (node->vtable.process == NULL && node->nInputs == 0 && node->nOutputs == 0)
    return;
  if (lg->sched.is_orphaned[nid]) // Node is orphaned
    return;
  if (node->nInputs < 0 || node->nOutputs < 0) // Invalid port counts
    return;

  // Set thread-local context for SUM nodes to access input count
  g_current_processing_node = node;
  g_current_processing_graph = lg;

  // === Use pre-cached IO pointers ===
  // Rebuild lazily if cache is invalid (topology changed). This is the
  // per-node guarantee; process_next_block also does an eager full-graph
  // pass, but we keep the lazy check here so any entry point (tests,
  // direct process_live_block calls, etc.) stays correct.
  if (!node->io_cache_valid) {
    rebuild_node_io_cache(lg, node, nframes);
  }

  // Pass the cached pointer arrays straight to the kernel — same contract
  // the kernels were written against pre-e44d655. No stack copy, no live
  // output re-resolution: the kernel sees exactly what the cache says.
  float **inPtrs = node->cached_inPtrs;
  float **outPtrs = node->cached_outPtrs;

  // Fallback to silence/scratch if no cached pointers (shouldn't happen)
  if (!inPtrs && node->nInputs > 0) {
    inPtrs = &lg->silence_buf; // Single pointer fallback
  }
  if (!outPtrs && node->nOutputs > 0) {
    outPtrs = &lg->scratch_null;
  }

  if (node->vtable.process) {
    uint64_t profile_start = graph_profile_node_begin();
    node->vtable.process((float *const *)inPtrs, (float *const *)outPtrs,
                         nframes, node->state, lg->buffers);
#ifdef AUDIOGRAPH_EXPERIMENTS
    graph_profile_node_end(nid, g_current_execution_slot, profile_start);
#else
    (void)profile_start;
#endif
    if (node->meter_slot > 0 && node->nOutputs > 0 && lg->node_meters)
      record_node_output_meter(lg, node, nid, outPtrs, nframes);
  }

  // Clear thread-local context
  g_current_processing_node = NULL;
  g_current_processing_graph = NULL;
}


#if AUDIOGRAPH_CRITICAL_PATH_FIRST
// Monotonic clock in whatever unit is cheapest to read. Costs are only ever
// compared with each other, so the unit does not matter.
static inline uint64_t cost_clock(void) {
#ifdef __APPLE__
  return mach_absolute_time();
#else
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
#endif
}

static float cost_ticks_per_us(void) {
#ifdef __APPLE__
  static float ticks = 0.0f; // audio thread only
  if (ticks == 0.0f) {
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    ticks = 1000.0f * (float)tb.denom / (float)tb.numer;
  }
  return ticks;
#else
  return 1000.0f;
#endif
}

// Sources are started in priority order, but only coarsely: priorities are
// cut into this many bands, and sorting by band is stable. Exact order would
// reshuffle hundreds of near-equal sources every time their measured costs
// wobble; within a band they stay in the order they were in, which starts as
// node-id order, the order their buffers were allocated in.
#define SOURCE_PRIORITY_BANDS 64

// Recompute every scheduled node's priority from the measured costs and put
// the source list in priority order. Audio thread, between blocks, with no
// worker in the session. No allocation, and linear: one pass over nodes and
// edges and a counting sort of the sources.
//
// A node's priority is its own cost plus the largest priority among its
// successors: the time the block still needs after this node starts, however
// many threads there are. Running the highest-priority ready node first keeps
// the longest dependency chain moving instead of leaving it queued behind
// cheap unrelated nodes.
static void update_node_priorities(LiveGraph *lg) {
  lg->sched.priority_stale = false;
  const int count = lg->sched.order_count;
  if (count <= 0)
    return; // no topological order to walk (cycle, or diagnostics build)
  const int32_t *order = lg->sched.order;
  float *priority = lg->sched.node_priority;
  const float *cost = lg->sched.node_cost;
  float top = 0.0f, total = 0.0f;
  for (int k = count - 1; k >= 0; k--) {
    const int nid = order[k];
    const RTNode *node = &lg->nodes[nid];
    float downstream = 0.0f;
    for (int i = 0; i < node->succCount; i++) {
      const int succ = node->succ[i];
      if (succ < 0 || succ >= lg->node_count || lg->sched.is_orphaned[succ])
        continue;
      if (priority[succ] > downstream)
        downstream = priority[succ];
    }
    priority[nid] = cost[nid] + downstream;
    total += cost[nid];
    if (priority[nid] > top)
      top = priority[nid];
  }
  lg->sched.work_total = total;
  lg->sched.work_critical = top;
  const int n = lg->sched.source_count;
  if (top <= 0.0f || n < 2 || n > lg->node_capacity)
    return; // nothing measured yet, or nothing to order

  // Stable counting sort, highest band first.
  int32_t *src = lg->sched.source_nodes;
  int32_t *sorted = lg->sched.source_scratch;
  const float band_scale = (float)(SOURCE_PRIORITY_BANDS - 1) / top;
  int start[SOURCE_PRIORITY_BANDS + 1] = {0};
  for (int i = 0; i < n; i++)
    start[SOURCE_PRIORITY_BANDS - 1 - (int)(priority[src[i]] * band_scale)]++;
  for (int b = 0, at = 0; b < SOURCE_PRIORITY_BANDS; b++) {
    const int in_band = start[b];
    start[b] = at;
    at += in_band;
  }
  for (int i = 0; i < n; i++)
    sorted[start[SOURCE_PRIORITY_BANDS - 1 - (int)(priority[src[i]] * band_scale)]++] = src[i];
  memcpy(src, sorted, (size_t)n * sizeof(int32_t));
}

// Start of a block that runs through the ready queue: fold in the costs
// measured last block and decide whether to measure this one.
static inline void begin_block_priorities(LiveGraph *lg) {
  const bool measured = lg->sched.cost_measuring;
  if (measured)
    lg->sched.priority_stale = true;
  if (lg->sched.priority_stale)
    update_node_priorities(lg);
  if (measured) {
    // Peak of the total. Raised at once; lowered only after PEAK_HOLD
    // periodic measurements in a row came nowhere near it, and then by a
    // tenth at a time, so a quiet passage does not shrink the worker count ahead of
    // the loud one that follows. It follows the smoothed costs, not the raw
    // time of one block: a node that ran on a thread still waking up reads
    // several times too long, and more so the more threads are woken.
    const float total = lg->sched.work_total;
    if (total >= 0.8f * lg->sched.work_peak) {
      if (total > lg->sched.work_peak)
        lg->sched.work_peak = total;
      lg->sched.work_peak_age = 0;
    } else if (lg->sched.cost_block > AUDIOGRAPH_COST_MEASURE_WARMUP &&
               ++lg->sched.work_peak_age > AUDIOGRAPH_WORK_PEAK_HOLD) {
      // Only the periodic measurement ages the peak. The warm-up blocks that
      // follow every rebuild or load-change hint come four at a time, and a
      // run of edits in a quiet passage would otherwise use up the hold.
      lg->sched.work_peak *= 0.9f;
      if (total > lg->sched.work_peak)
        lg->sched.work_peak = total;
    }
  }
  if (lg->sched.full_hold > 0)
    lg->sched.full_hold--;
  const uint32_t block = lg->sched.cost_block++;
  // Without a serial plan priorities are never computed, so do not time.
  lg->sched.cost_measuring = lg->sched.order_count > 0 &&
                             (block < AUDIOGRAPH_COST_MEASURE_WARMUP ||
                              block % AUDIOGRAPH_COST_MEASURE_PERIOD == 0);
}
#endif

static inline void execute_and_fanout(LiveGraph *lg, int32_t nid, int nframes) {
  // Runs `nid`, then keeps going on this thread with one of the successors it
  // made ready. A node whose last input just arrived cannot have been seen by
  // any other thread yet, so handing it to the ready queue only to pop it
  // again buys nothing: a serial chain would pay a queue round-trip and a
  // possible worker wake per node. Any further ready successors do go to the
  // queue, so fan-out still spreads across workers.
  //
  // The chain's nodes are subtracted from jobsInFlight once, when the chain
  // ends, rather than one contended write per node: the count only has to be
  // exact when it reaches zero, and it cannot reach zero while this thread
  // still owes its own nodes.
  int completed = 0;
  for (;;) {
    if (nid < 0 || nid >= lg->node_count) {
      fprintf(stderr,
              "[audiograph] WARN: execute_and_fanout skipping invalid nid=%d "
              "(count=%d)\n",
              nid, lg->node_count);
      break;
    }
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
    atomic_store_explicit(&g_inflight_node_ids[g_current_execution_slot], nid,
                          memory_order_release);
#endif
#if AUDIOGRAPH_CRITICAL_PATH_FIRST
    if (lg->sched.cost_measuring) {
      const uint64_t started = cost_clock();
      bind_and_run_live(lg, nid, nframes);
      float took = (float)(cost_clock() - started);
      // Smoothed, and a reading far above the running cost is clipped, so a
      // run that was preempted moves the node a little, not to the front of
      // the graph. A node never measured before (cost 0) has nothing to
      // clip against and takes its first reading as is; the warm-up blocks
      // that follow pull a bad one back.
      float *cost = &lg->sched.node_cost[nid];
      if (*cost > 0.0f) {
        if (took > 4.0f * *cost)
          took = 4.0f * *cost;
        *cost += 0.25f * (took - *cost);
      } else {
        *cost = took;
      }
    } else
#endif
    bind_and_run_live(lg, nid, nframes); // uses silence/scratch for missing ports

    RTNode *node = &lg->nodes[nid];
    int32_t next = -1; // ready successor to run inline after this node

    // OPTIMIZATION: Check if we have any successors before the loop
    // This avoids cache misses on is_orphaned for leaf nodes
    if (node->succCount > 0) {
      // Notify successors (node-level)
      // Use release semantics to ensure our output buffer writes are visible
      for (int i = 0; i < node->succCount; i++) {
        int succ = node->succ[i];
        if (succ < 0 || succ >= lg->node_count) {
          continue;
        }
        if (lg->sched.is_orphaned[succ]) {
          continue;
        }
        // Release publishes this node's output buffer to whoever runs the
        // successor. Acquire is for the case where that is this thread: the
        // decrement that reaches zero is then the only synchronisation with
        // the successor's OTHER producers (no queue pop in between), so it
        // must also acquire their buffer writes. With release alone the
        // inline successor could read a stale input on weakly ordered CPUs.
        int prev_pending = atomic_fetch_sub_explicit(&lg->sched.pending[succ], 1,
                                                     memory_order_acq_rel);
        if (prev_pending == 1) {
          // Keep one ready successor for ourselves and publish the other so
          // another thread can start on it now: the one heading the longer
          // remaining chain stays here, where it starts with no queue
          // round-trip. On a tie (no costs measured yet) the most recent
          // one stays.
#if AUDIOGRAPH_CRITICAL_PATH_FIRST
          if (next >= 0 && lg->sched.node_priority[succ] <
                               lg->sched.node_priority[next]) {
            schedule_ready_node(lg, succ, nframes);
            continue;
          }
#endif
          if (next >= 0)
            schedule_ready_node(lg, next, nframes);
          next = succ;
        }
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
        else if (prev_pending <= 0) {
          RTNode *succ_node = &lg->nodes[succ];
          fprintf(stderr,
                  "[audiograph] WARN: pending underflow/duplicate fanout src=%d(%s) succ=%d(%s) prev_pending=%d indegree=%d\n",
                  nid, node->debug_name ? node->debug_name : "<unnamed>", succ,
                  succ_node->debug_name ? succ_node->debug_name : "<unnamed>",
                  prev_pending, lg->sched.indegree[succ]);
        }
#endif
      }
    }

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
    // Log completion and decrement counters BEFORE marking node as done.
    // This ensures that if a stall diagnostic sees pending=-3, the matching
    // jobsInFlight-- has already happened. Previously, pending was set first,
    // which created a window where a node appeared "done" in diagnostics
    // without its jobsInFlight decrement being visible.
    uint64_t completion_seq =
        atomic_fetch_add_explicit(&g_completion_seq, 1, memory_order_acq_rel);
    int completion_slot = (int)(completion_seq % COMPLETION_LOG_CAPACITY);
    atomic_store_explicit(&g_completion_log_nodes[completion_slot], nid,
                          memory_order_release);
    atomic_store_explicit(&g_completion_log_seq[completion_slot], completion_seq + 1,
                          memory_order_release);
    lg->sched.completed_this_block[nid] = true;
    atomic_fetch_add_explicit(&g_completed_jobs, 1, memory_order_release);
    int remaining_jobs = atomic_fetch_sub_explicit(&lg->sched.jobsInFlight, 1,
                                                    memory_order_acq_rel) - 1;
    // Mark done AFTER accounting — a node with pending=-3 is now guaranteed
    // to have been fully counted in completed_jobs and jobsInFlight.
    atomic_store_explicit(&lg->sched.pending[nid], PENDING_DONE_SENTINEL,
                          memory_order_release);
    atomic_store_explicit(&g_inflight_node_ids[g_current_execution_slot], -1,
                          memory_order_release);
    if (remaining_jobs == 0)
      rq_finish(lg->sched.readyQueue);
#else
    completed++;
#endif

    if (next < 0)
      break;
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
    // Same claim a queue pop would have made (pending 0 -> RUNNING).
    if (!claim_ready_node(lg, next))
      break;
#endif
#ifdef __linux__
    // A long inline chain must still reach RealtimeKit's CPU-budget
    // checkpoint; the per-job call sites only run once the chain returns.
    checkpoint_rtkit_cpu_budget(g_thread_checkpoint_policy);
#endif
    nid = next;
  }

  // Publish this chain's output writes before signaling global block
  // completion. The audio thread waits on jobsInFlight with acquire loads, so
  // the final transition to zero must carry release semantics.
  if (completed > 0 &&
      atomic_fetch_sub_explicit(&lg->sched.jobsInFlight, completed,
                                memory_order_acq_rel) == completed)
    rq_finish(lg->sched.readyQueue);
}

// Next source node for this thread, from its current claim or a new one.
// `next`/`end` are the caller's claim (start both at 0). Sources are all ready
// when the block opens and none appear later, so they do not need the ready
// queue: no cell to write, no pop, one atomic add per claim.
static inline bool next_source_node(LiveGraph *lg, int *next, int *end,
                                    int32_t *nid) {
  if (*next >= *end) {
    const int count = lg->sched.source_count;
    // Cheap exit once they are gone: nobody writes the cursor any more, so
    // this read stays in every core's cache.
    if (atomic_load_explicit(&lg->sched.source_cursor, memory_order_relaxed) >= count)
      return false;
    const int chunk = lg->sched.source_chunk;
    int begin = atomic_fetch_add_explicit(&lg->sched.source_cursor, chunk,
                                          memory_order_relaxed);
    if (begin >= count)
      return false;
    *next = begin;
    *end = begin + chunk < count ? begin + chunk : count;
  }
  *nid = lg->sched.source_nodes[(*next)++];
  return true;
}

static inline bool try_execute_ready_node(LiveGraph *lg, int32_t nid,
                                          int nframes) {
  if (nid < 0 || nid >= lg->node_count) {
    fprintf(stderr,
            "[audiograph] WARN: invalid ready job id %d (node_count=%d)\n",
            nid, lg->node_count);
    return false;
  }
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  if (!claim_ready_node(lg, nid)) {
    return false;
  }
#endif
  atomic_fetch_add_explicit(&g_active_job_count, 1, memory_order_acq_rel);
  execute_and_fanout(lg, nid, nframes);
  atomic_fetch_sub_explicit(&g_active_job_count, 1, memory_order_acq_rel);
  return true;
}

static inline void schedule_ready_node(LiveGraph *lg, int32_t nid, int nframes) {
  ReadyQ *q = lg->sched.readyQueue;

  for (;;) {
    if (rq_push(q, nid)) {
      return;
    }

    // A bounded ready queue can fill in very wide/heavy graphs. Spinning here
    // can deadlock if every active audio/worker thread is also trying to
    // enqueue. Help the scheduler make progress by draining an already-ready
    // job, then retry the enqueue.
    int32_t other;
    if (rq_try_pop(q, &other)) {
      (void)try_execute_ready_node(lg, other, nframes);
      continue;
    }

    // If the queue looked full but another thread drained it first, retry.
    if (rq_push(q, nid)) {
      return;
    }

    // Last-resort progress path: the node is ready now, so running it inline
    // is equivalent to popping it from the ready queue.
    (void)try_execute_ready_node(lg, nid, nframes);
    return;
  }
}

// Check if a node has any connected outputs (for scheduling)
static inline bool node_has_any_output_connected(LiveGraph *lg, int node_id) {
  RTNode *node = &lg->nodes[node_id];
  if (!node->outEdgeId)
    return false;

  for (int i = 0; i < node->nOutputs; i++) {
    if (node->outEdgeId[i] >= 0)
      return true;
  }
  return false;
}

typedef struct {
  int total_jobs;
  int source_count;
  int orphaned_count;
  int deleted_count;
} GraphTraceCounts;

static GraphTraceCounts graph_trace_count_scheduler(LiveGraph *lg) {
  GraphTraceCounts counts = {0, 0, 0, 0};
  if (!lg) {
    return counts;
  }

  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    if (deleted) {
      counts.deleted_count++;
      continue;
    }
    if (lg->sched.is_orphaned && lg->sched.is_orphaned[i]) {
      counts.orphaned_count++;
      continue;
    }

    bool has_out = node_has_any_output_connected(lg, i);
    bool is_sink = !has_out && lg->sched.indegree && lg->sched.indegree[i] > 0;
    if (has_out || is_sink) {
      counts.total_jobs++;
      if (lg->sched.indegree && lg->sched.indegree[i] == 0 && has_out) {
        counts.source_count++;
      }
    }
  }

  return counts;
}

static float graph_trace_peak(const float *output_buffer, int nframes, int channels) {
  float peak = 0.0f;
  if (!output_buffer || nframes <= 0 || channels <= 0) {
    return peak;
  }
  size_t total = (size_t)nframes * (size_t)channels;
  for (size_t i = 0; i < total; i++) {
    float sample = output_buffer[i];
    float mag = sample < 0.0f ? -sample : sample;
    if (mag > peak) {
      peak = mag;
    }
  }
  return peak;
}

static float graph_trace_mono_peak(const float *buffer, int nframes) {
  float peak = 0.0f;
  if (!buffer || nframes <= 0) {
    return peak;
  }
  for (int i = 0; i < nframes; i++) {
    float sample = buffer[i];
    float mag = sample < 0.0f ? -sample : sample;
    if (mag > peak) {
      peak = mag;
    }
  }
  return peak;
}

static bool graph_trace_name_matches(const char *name) {
  if (!name) {
    return false;
  }
  return strstr(name, "_pan") || strstr(name, "_filter") ||
         strstr(name, "_delay") || strstr(name, "_sum") ||
         strstr(name, "_send") || strstr(name, "bus_L") ||
         strstr(name, "bus_R") || strstr(name, "reverb") ||
         strcmp(name, "SUM") == 0;
}

static float graph_trace_edge_peak(LiveGraph *lg, int edge_id, int nframes) {
  if (!lg || edge_id < 0 || edge_id >= lg->edge_capacity) {
    return 0.0f;
  }
  LiveEdge *edge = &lg->edges[edge_id];
  if (!edge->in_use || !edge->buf) {
    return 0.0f;
  }
  return graph_trace_mono_peak(edge->buf, nframes);
}

static void graph_trace_dump_node_io(LiveGraph *lg, int nid, int nframes) {
  if (!lg || nid < 0 || nid >= lg->node_count) {
    return;
  }

  RTNode *node = &lg->nodes[nid];
  const char *name = node->debug_name ? node->debug_name : "<unnamed>";
  bool deleted =
      (node->vtable.process == NULL && node->nInputs == 0 && node->nOutputs == 0);

  fprintf(stderr,
          "[audiograph-trace] route-node id=%d logical=%llu name=%s nIn=%d nOut=%d indegree=%d succ=%d orphaned=%d deleted=%d\n",
          nid, (unsigned long long)node->logical_id, name, node->nInputs,
          node->nOutputs,
          (lg->sched.indegree && nid < lg->node_count) ? lg->sched.indegree[nid]
                                                       : -1,
          node->succCount,
          (lg->sched.is_orphaned && nid < lg->node_count &&
           lg->sched.is_orphaned[nid])
              ? 1
              : 0,
          deleted ? 1 : 0);

  for (int port = 0; port < node->nInputs; port++) {
    int edge_id = node->inEdgeId ? node->inEdgeId[port] : -1;
    int src = (edge_id >= 0 && edge_id < lg->edge_capacity)
                  ? lg->edges[edge_id].src_node
                  : -1;
    int src_port = (edge_id >= 0 && edge_id < lg->edge_capacity)
                       ? lg->edges[edge_id].src_port
                       : -1;
    const char *src_name =
        (src >= 0 && src < lg->node_count && lg->nodes[src].debug_name)
            ? lg->nodes[src].debug_name
            : "<none>";
    fprintf(stderr,
            "[audiograph-trace] route-in node=%d name=%s port=%d edge=%d peak=%0.6f src=%d src_port=%d src_name=%s\n",
            nid, name, port, edge_id, graph_trace_edge_peak(lg, edge_id, nframes),
            src, src_port, src_name);
  }

  for (int port = 0; port < node->nOutputs; port++) {
    int edge_id = node->outEdgeId ? node->outEdgeId[port] : -1;
    int refcount = (edge_id >= 0 && edge_id < lg->edge_capacity)
                       ? lg->edges[edge_id].refcount
                       : 0;
    fprintf(stderr,
            "[audiograph-trace] route-out node=%d name=%s port=%d edge=%d peak=%0.6f refcount=%d\n",
            nid, name, port, edge_id,
            graph_trace_edge_peak(lg, edge_id, nframes), refcount);
  }
}

static void graph_trace_dump_signal_path(LiveGraph *lg, int nframes,
                                         const char *reason) {
  if (!lg || nframes <= 0) {
    return;
  }

  fprintf(stderr, "[audiograph-trace] signal dump begin reason=%s nframes=%d\n",
          reason ? reason : "<none>", nframes);

  int output_node = find_live_output(lg);
  if (output_node >= 0 && output_node < lg->node_count) {
    RTNode *dac = &lg->nodes[output_node];
    for (int ch = 0; ch < dac->nInputs; ch++) {
      int eid = dac->inEdgeId ? dac->inEdgeId[ch] : -1;
      int src = (eid >= 0 && eid < lg->edge_capacity) ? lg->edges[eid].src_node : -1;
      int src_port = (eid >= 0 && eid < lg->edge_capacity) ? lg->edges[eid].src_port : -1;
      float peak = (eid >= 0 && eid < lg->edge_capacity)
                       ? graph_trace_mono_peak(lg->edges[eid].buf, nframes)
                       : 0.0f;
      const char *src_name =
          (src >= 0 && src < lg->node_count && lg->nodes[src].debug_name)
              ? lg->nodes[src].debug_name
              : "<none>";
      fprintf(stderr,
              "[audiograph-trace] dac-input ch=%d edge=%d peak=%0.6f src=%d src_port=%d src_name=%s\n",
              ch, eid, peak, src, src_port, src_name);
    }
  }

  enum { TOP_EDGE_COUNT = 12 };
  float top_peak[TOP_EDGE_COUNT] = {0};
  int top_edge[TOP_EDGE_COUNT];
  for (int i = 0; i < TOP_EDGE_COUNT; i++) {
    top_edge[i] = -1;
  }

  for (int eid = 0; eid < lg->edge_capacity; eid++) {
    LiveEdge *edge = &lg->edges[eid];
    if (!edge->in_use || !edge->buf) {
      continue;
    }
    float peak = graph_trace_mono_peak(edge->buf, nframes);
    for (int rank = 0; rank < TOP_EDGE_COUNT; rank++) {
      if (peak <= top_peak[rank]) {
        continue;
      }
      for (int move = TOP_EDGE_COUNT - 1; move > rank; move--) {
        top_peak[move] = top_peak[move - 1];
        top_edge[move] = top_edge[move - 1];
      }
      top_peak[rank] = peak;
      top_edge[rank] = eid;
      break;
    }
  }

  for (int rank = 0; rank < TOP_EDGE_COUNT; rank++) {
    int eid = top_edge[rank];
    if (eid < 0) {
      continue;
    }
    LiveEdge *edge = &lg->edges[eid];
    int src = edge->src_node;
    const char *src_name =
        (src >= 0 && src < lg->node_count && lg->nodes[src].debug_name)
            ? lg->nodes[src].debug_name
            : "<none>";
    fprintf(stderr,
            "[audiograph-trace] top-edge rank=%d edge=%d peak=%0.6f src=%d src_port=%d refcount=%d src_name=%s\n",
              rank + 1, eid, top_peak[rank], src, edge->src_port, edge->refcount,
            src_name);
  }

  fprintf(stderr, "[audiograph-trace] route dump begin\n");
  for (int nid = 0; nid < lg->node_count; nid++) {
    RTNode *node = &lg->nodes[nid];
    if (!graph_trace_name_matches(node->debug_name)) {
      continue;
    }
    graph_trace_dump_node_io(lg, nid, nframes);
  }
  fprintf(stderr, "[audiograph-trace] route dump end\n");

  fprintf(stderr, "[audiograph-trace] signal dump end\n");
}

static void graph_trace_log_block(LiveGraph *lg, int nframes, float peak,
                                  bool topology_event, bool edits_ok) {
  if (!lg || !atomic_load_explicit(&g_engine.graph_log, memory_order_acquire)) {
    return;
  }

  uint64_t block = atomic_fetch_add_explicit(&g_graph_trace_block_counter, 1,
                                             memory_order_acq_rel) +
                   1;
  bool silent = peak <= 0.000001f;
  uint32_t silent_streak = 0;
  if (silent) {
    silent_streak =
        atomic_fetch_add_explicit(&g_graph_trace_silent_streak, 1,
                                  memory_order_acq_rel) +
        1;
  } else {
    atomic_store_explicit(&g_graph_trace_silent_streak, 0, memory_order_release);
  }

  bool periodic = (block % 86u) == 0;
  bool silent_checkpoint =
      silent && (silent_streak == 1 || silent_streak == 16 ||
                 (silent_streak % 128u) == 0);
  if (!topology_event && edits_ok && !periodic && !silent_checkpoint) {
    return;
  }

  int ready_qlen = 0;
  int ready_waiters = 0;
  uint64_t ready_head = 0;
  uint64_t ready_tail = 0;
  uint32_t ready_mask = 0;
  if (lg->sched.readyQueue) {
    ready_qlen =
        atomic_load_explicit(&lg->sched.readyQueue->qlen, memory_order_acquire);
    ready_waiters =
        atomic_load_explicit(&lg->sched.readyQueue->waiters, memory_order_acquire);
    if (lg->sched.readyQueue->ring) {
      ready_head = atomic_load_explicit(&lg->sched.readyQueue->ring->head,
                                        memory_order_acquire);
      ready_tail = atomic_load_explicit(&lg->sched.readyQueue->ring->tail,
                                        memory_order_acquire);
      ready_mask = lg->sched.readyQueue->ring->mask;
    }
  }

  GraphTraceCounts counts = graph_trace_count_scheduler(lg);
  int jobs = atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire);
  int active_jobs = atomic_load_explicit(&g_active_job_count, memory_order_acquire);
  int active_workers =
      atomic_load_explicit(&g_engine.activeWorkerLimit, memory_order_acquire);
  uint32_t param_head = 0;
  uint32_t param_tail = 0;
  if (lg->params) {
    param_head = atomic_load_explicit(&lg->params->head, memory_order_acquire);
    param_tail = atomic_load_explicit(&lg->params->tail, memory_order_acquire);
  }
  uint64_t param_pushes =
      atomic_load_explicit(&g_param_push_count, memory_order_acquire);
  uint64_t param_fails =
      atomic_load_explicit(&g_param_push_fail_count, memory_order_acquire);
  uint64_t param_applied =
      atomic_load_explicit(&g_param_apply_count, memory_order_acquire);
  uint64_t event_pushes =
      atomic_load_explicit(&g_block_event_push_count, memory_order_acquire);
  uint64_t event_fails =
      atomic_load_explicit(&g_block_event_push_fail_count, memory_order_acquire);
  uint64_t events_applied =
      atomic_load_explicit(&g_block_event_apply_count, memory_order_acquire);
  uint64_t events_stale =
      atomic_load_explicit(&g_block_event_drop_stale_count, memory_order_acquire);
  uint64_t events_invalid =
      atomic_load_explicit(&g_block_event_drop_invalid_count, memory_order_acquire);
  uint64_t events_unsupported = atomic_load_explicit(
      &g_block_event_drop_unsupported_count, memory_order_acquire);
  uint64_t events_rejected = atomic_load_explicit(
      &g_block_event_schedule_reject_count, memory_order_acquire);

  fprintf(stderr,
          "[audiograph-trace] block=%llu nframes=%d peak=%0.6f silent_streak=%u topology_event=%d edits_ok=%d jobsInFlight=%d activeJobs=%d readyQ=%d waiters=%d readyHead=%llu readyTail=%llu readyMask=%u node_count=%d cached_total_jobs=%d recounted_total_jobs=%d source_count=%d recounted_source_count=%d orphaned=%d deleted=%d dirty=%d has_cycle=%d workers=%d active_workers=%d param_backlog=%u param_head=%u param_tail=%u param_pushes=%llu param_applied=%llu param_fails=%llu event_pushes=%llu event_applied=%llu event_fails=%llu event_stale=%llu event_invalid=%llu event_unsupported=%llu event_rejected=%llu\n",
          (unsigned long long)block, nframes, peak, silent_streak,
          topology_event ? 1 : 0, edits_ok ? 1 : 0, jobs, active_jobs,
          ready_qlen, ready_waiters, (unsigned long long)ready_head,
          (unsigned long long)ready_tail, ready_mask, lg->node_count,
          lg->sched.cached_total_jobs, counts.total_jobs, lg->sched.source_count,
          counts.source_count, counts.orphaned_count, counts.deleted_count,
          lg->sched.dirty ? 1 : 0, lg->sched.has_cycle ? 1 : 0,
          g_engine.workerCount, active_workers, param_head - param_tail, param_head,
          param_tail, (unsigned long long)param_pushes,
          (unsigned long long)param_applied, (unsigned long long)param_fails,
          (unsigned long long)event_pushes, (unsigned long long)events_applied,
          (unsigned long long)event_fails, (unsigned long long)events_stale,
          (unsigned long long)events_invalid,
          (unsigned long long)events_unsupported,
          (unsigned long long)events_rejected);

  if (silent_checkpoint &&
      (silent_streak == 1 || silent_streak == 16 ||
       (silent_streak % 128u) == 0)) {
    graph_trace_dump_signal_path(lg, nframes,
                                 silent_streak == 1 ? "first-silent"
                                                    : "silent-checkpoint");
  }
}

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
static void dump_stalled_nodes(LiveGraph *lg) {
  if (!lg) {
    return;
  }

  int blocked_count = 0;
  int ready_count = 0;
  int running_count = 0;
  int done_count = 0;
  int orphaned_count = 0;
  int deleted_count = 0;

  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    bool orphaned = lg->sched.is_orphaned[i];
    int pending = atomic_load_explicit(&lg->sched.pending[i], memory_order_acquire);

    if (deleted) {
      deleted_count++;
      continue;
    }
    if (orphaned) {
      orphaned_count++;
      continue;
    }

    if (pending > 0) {
      blocked_count++;
    } else if (pending == 0) {
      ready_count++;
    } else if (pending == PENDING_RUNNING_SENTINEL) {
      running_count++;
    } else if (pending == PENDING_DONE_SENTINEL) {
      done_count++;
    }
  }

  fprintf(stderr,
          "[audiograph] stalled-node summary blocked=%d ready=%d running=%d done=%d orphaned=%d deleted=%d\n",
          blocked_count, ready_count, running_count, done_count, orphaned_count,
          deleted_count);
  fprintf(stderr, "[audiograph] stalled-node dump begin\n");
  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    int pending = atomic_load_explicit(&lg->sched.pending[i], memory_order_acquire);
    int indegree = lg->sched.indegree[i];
    bool orphaned = lg->sched.is_orphaned[i];
    bool has_out = node_has_any_output_connected(lg, i);

    bool is_active_negative = !orphaned && !deleted &&
                              (pending == PENDING_RUNNING_SENTINEL ||
                               pending == PENDING_DONE_SENTINEL);
    if (pending < 0 && !orphaned && !deleted && !is_active_negative) {
      continue;
    }

    fprintf(stderr,
            "[audiograph] stalled-node id=%d logical=%llu pending=%d indegree=%d orphaned=%d deleted=%d succCount=%d nIn=%d nOut=%d hasOut=%d name=%s\n",
            i, (unsigned long long)node->logical_id, pending, indegree,
            orphaned ? 1 : 0, deleted ? 1 : 0, node->succCount, node->nInputs,
            node->nOutputs, has_out ? 1 : 0,
            node->debug_name ? node->debug_name : "<unnamed>");
  }
  fprintf(stderr, "[audiograph] stalled-node dump end\n");

  // Identify "ghost" nodes: pending=-3 but never went through completion this block.
  // This is the primary diagnostic for the 1-off jobsInFlight stall.
  int ghost_count = 0;
  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    int pending = atomic_load_explicit(&lg->sched.pending[i], memory_order_acquire);
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    bool orphaned = lg->sched.is_orphaned[i];
    if (deleted || orphaned) continue;
    if (pending == PENDING_DONE_SENTINEL && !lg->sched.completed_this_block[i]) {
      fprintf(stderr,
              "[audiograph] GHOST NODE id=%d logical=%llu indegree=%d succCount=%d nIn=%d nOut=%d name=%s\n",
              i, (unsigned long long)node->logical_id, lg->sched.indegree[i],
              node->succCount, node->nInputs, node->nOutputs,
              node->debug_name ? node->debug_name : "<unnamed>");
      ghost_count++;
    }
  }
  if (ghost_count > 0) {
    fprintf(stderr, "[audiograph] ghost node count=%d (pending=-3 but not completed this block)\n", ghost_count);
  }
}

typedef struct {
  int total_jobs;
  int source_count;
} SchedulingCounts;

static SchedulingCounts recount_scheduling_counts(LiveGraph *lg, bool dump_nodes,
                                                  const char *reason) {
  SchedulingCounts counts = {0, 0};
  if (!lg) {
    return counts;
  }

  if (dump_nodes) {
    fprintf(stderr, "[audiograph] scheduling recount begin reason=%s\n",
            reason ? reason : "<none>");
  }

  for (int i = 0; i < lg->node_count; i++) {
    RTNode *node = &lg->nodes[i];
    bool deleted = (node->vtable.process == NULL && node->nInputs == 0 &&
                    node->nOutputs == 0);
    bool orphaned = lg->sched.is_orphaned[i];
    bool has_out = node_has_any_output_connected(lg, i);
    bool is_sink = !has_out && lg->sched.indegree[i] > 0;

    if (deleted || orphaned) {
      continue;
    }

    if (has_out || is_sink) {
      counts.total_jobs++;
      if (dump_nodes) {
        fprintf(stderr,
                "[audiograph] recount-job id=%d logical=%llu indegree=%d hasOut=%d isSink=%d succCount=%d nIn=%d nOut=%d name=%s\n",
                i, (unsigned long long)node->logical_id, lg->sched.indegree[i],
                has_out ? 1 : 0, is_sink ? 1 : 0, node->succCount, node->nInputs,
                node->nOutputs, node->debug_name ? node->debug_name : "<unnamed>");
      }
      if (lg->sched.indegree[i] == 0 && has_out) {
        counts.source_count++;
      }
    }
  }

  if (dump_nodes) {
    fprintf(stderr,
            "[audiograph] scheduling recount end reason=%s total_jobs=%d source_count=%d cached_total_jobs=%d cached_source_count=%d\n",
            reason ? reason : "<none>", counts.total_jobs, counts.source_count,
            lg->sched.cached_total_jobs, lg->sched.source_count);
  }

  return counts;
}

static void dump_cached_source_nodes(LiveGraph *lg) {
  if (!lg) {
    return;
  }
  fprintf(stderr, "[audiograph] cached source nodes begin\n");
  for (int idx = 0; idx < lg->sched.source_count; idx++) {
    int nid = lg->sched.source_nodes[idx];
    if (nid < 0 || nid >= lg->node_count) {
      fprintf(stderr, "[audiograph] cached-source idx=%d nid=%d INVALID\n", idx, nid);
      continue;
    }
    RTNode *node = &lg->nodes[nid];
    fprintf(stderr,
            "[audiograph] cached-source idx=%d nid=%d logical=%llu indegree=%d succCount=%d nIn=%d nOut=%d name=%s\n",
            idx, nid, (unsigned long long)node->logical_id, lg->sched.indegree[nid],
            node->succCount, node->nInputs, node->nOutputs,
            node->debug_name ? node->debug_name : "<unnamed>");
  }
  fprintf(stderr, "[audiograph] cached source nodes end\n");
}

static void dump_ready_queue_state(LiveGraph *lg) {
  if (!lg || !lg->sched.readyQueue || !lg->sched.readyQueue->ring) {
    return;
  }
  ReadyQ *q = lg->sched.readyQueue;
  MPMCQueue *ring = q->ring;
  int qlen = atomic_load_explicit(&q->qlen, memory_order_acquire);
  int waiters = atomic_load_explicit(&q->waiters, memory_order_acquire);
  uint64_t head = atomic_load_explicit(&ring->head, memory_order_acquire);
  uint64_t tail = atomic_load_explicit(&ring->tail, memory_order_acquire);
  fprintf(stderr,
          "[audiograph] readyq state qlen=%d waiters=%d head=%llu tail=%llu mask=%u approx_ring_count=%llu\n",
          qlen, waiters, (unsigned long long)head, (unsigned long long)tail,
          ring->mask, (unsigned long long)(head - tail));
}
#endif

// ===================== OPTIMIZATION: Scheduling Cache =====================
// Instead of O(n) scans every block, we cache source nodes and job counts.
// The cache is rebuilt only when topology changes (scheduling_dirty flag).

// A node's pending count at the start of a pass over the graph: its indegree,
// or -1 for a slot that is deleted or orphaned and must never run.
static inline int initial_pending(const LiveGraph *lg, int i) {
  return (node_is_deleted(&lg->nodes[i]) || lg->sched.is_orphaned[i])
             ? -1
             : lg->sched.indegree[i];
}

// Runs at the start of every block, on the audio thread, before any worker is
// woken, so it is time taken straight off the block. Reading each node record
// to decide cost 6-16 us on the benchmark graphs; the answers only change
// with the topology, so rebuild_scheduling_cache keeps them in pending_init.
static inline void reset_pending_counts(LiveGraph *lg) {
  const int32_t *init = lg->sched.pending_init;
  // A node added since the last rebuild without marking the cache dirty has
  // no entry yet. It starts orphaned, so it must not run: -1, as before.
  int known = lg->sched.pending_init_count;
  if (known > lg->node_count)
    known = lg->node_count;
  for (int i = known; i < lg->node_count; i++)
    atomic_store_explicit(&lg->sched.pending[i], -1, memory_order_relaxed);
  for (int i = 0; i < known; i++) {
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
    if (init[i] != initial_pending(lg, i))
      fprintf(stderr,
              "[audiograph] WARN: stale pending_init for node %d (%d, now %d): "
              "a topology edit did not mark the scheduling cache dirty\n",
              i, init[i], initial_pending(lg, i));
#endif
    atomic_store_explicit(&lg->sched.pending[i], init[i], memory_order_relaxed);
  }
}

#if !AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
// Precompute the order a block runs in when no worker takes part, so that
// block needs no ready queue, no pending counters and no per-node atomics: it
// is a plain loop over this array. Readiness follows the same rule
// execute_and_fanout applies at run time (same successor lists, same orphan
// skip), so the plan holds the same nodes the queue path would run; the order
// among ready nodes is depth-first. The pending array is the scratch space —
// it is reset at the start of any block that does use it. If the replay does
// not account for every scheduled job the plan is discarded and the queue
// path runs as before.
static void build_serial_order(LiveGraph *lg, int totalJobs) {
  lg->sched.order_count = -1;
  if (lg->sched.has_cycle || totalJobs <= 0 || !lg->sched.order ||
      totalJobs > lg->node_capacity)
    return;

  reset_pending_counts(lg);

  // Depth-first replay: a node that becomes ready runs before older ready
  // nodes, the same policy as the inline successor at run time. That keeps a
  // buffer's producer next to its consumer, so it is still in cache when read
  // (breadth-first would run every source in the graph before any consumer).
  // The ready stack lives in the tail of the same array, growing down, while
  // the output grows up from the front; a node is in exactly one of the two,
  // so they cannot collide while the replay stays within totalJobs.
  int32_t *order = lg->sched.order;
  int out = 0, sp = totalJobs;
  for (int i = lg->sched.source_count - 1; i >= 0; i--) {
    if (sp <= out)
      return;
    order[--sp] = lg->sched.source_nodes[i];
  }

  while (sp < totalJobs) {
    int32_t nid = order[sp++];
    order[out++] = nid;
    RTNode *node = &lg->nodes[nid];
    for (int i = 0; i < node->succCount; i++) {
      int succ = node->succ[i];
      if (succ < 0 || succ >= lg->node_count || lg->sched.is_orphaned[succ])
        continue;
      int left = atomic_load_explicit(&lg->sched.pending[succ],
                                      memory_order_relaxed) - 1;
      atomic_store_explicit(&lg->sched.pending[succ], left,
                            memory_order_relaxed);
      if (left == 0) {
        if (sp <= out)
          return; // more ready nodes than scheduled jobs: do not trust it
        order[--sp] = succ;
      }
    }
  }

  if (out == totalJobs)
    lg->sched.order_count = out;
}
#endif

static void rebuild_scheduling_cache(LiveGraph *lg) {
  int totalJobs = 0;
  int sourceCount = 0;

  // Count sources first to check capacity
  for (int i = 0; i < lg->node_count; i++) {
    bool deleted = (lg->nodes[i].vtable.process == NULL &&
                    lg->nodes[i].nInputs == 0 && lg->nodes[i].nOutputs == 0);
    if (deleted || lg->sched.is_orphaned[i])
      continue;

    bool hasOut = node_has_any_output_connected(lg, i);
    bool isSink = !hasOut && lg->sched.indegree[i] > 0;

    if (hasOut || isSink) {
      totalJobs++;
      if (lg->sched.indegree[i] == 0 && hasOut) {
        sourceCount++;
      }
    }
  }

  // Grow source_nodes array if needed
  if (sourceCount > lg->sched.source_capacity) {
    int new_cap = lg->sched.source_capacity;
    while (new_cap < sourceCount)
      new_cap *= 2;
    int32_t *new_sources = realloc(lg->sched.source_nodes, new_cap * sizeof(int32_t));
    if (new_sources) {
      lg->sched.source_nodes = new_sources;
      lg->sched.source_capacity = new_cap;
    }
  }

  // Build source list
  lg->sched.source_count = 0;
  for (int i = 0; i < lg->node_count; i++) {
    bool deleted = (lg->nodes[i].vtable.process == NULL &&
                    lg->nodes[i].nInputs == 0 && lg->nodes[i].nOutputs == 0);
    if (deleted || lg->sched.is_orphaned[i])
      continue;

    if (lg->sched.indegree[i] == 0 && node_has_any_output_connected(lg, i)) {
      if (lg->sched.source_count < lg->sched.source_capacity) {
        lg->sched.source_nodes[lg->sched.source_count++] = i;
      }
    }
  }

  // Detect cycles at topology-change time (not every block!)
  lg->sched.has_cycle = (totalJobs > 0 && lg->sched.source_count == 0);

  lg->sched.cached_total_jobs = totalJobs;
  for (int i = 0; i < lg->node_count; i++)
    lg->sched.pending_init[i] = initial_pending(lg, i);
  lg->sched.pending_init_count = lg->node_count;
#if !AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  build_serial_order(lg, totalJobs);
#endif
  // The source list was just rebuilt in id order and the chains changed:
  // re-derive priorities from the costs already known, and time the next few
  // blocks to pick up nodes that are new.
  lg->sched.priority_stale = true;
  lg->sched.cost_block = 0;
  lg->sched.dirty = false;
}

// Most workers this graph is allowed, from its shape alone.
static int node_count_worker_limit(LiveGraph *lg) {
  int max_workers = g_engine.workerCount;
  if (max_workers <= 0 || !lg)
    return 0;

  int jobs = lg->sched.cached_total_jobs;
  int sources = lg->sched.source_count;

  // Worker wake/sync overhead dominates tiny and mostly-serial graphs.
  if (jobs < 24)
    return 0;

  // Scale up conservatively with available work. Initial source width is only a
  // soft cap: many useful audio graphs start at one source and fan out later.
  int active = jobs / 24; // 24..47 jobs => 1 worker, 48..71 => 2, ...
  if (sources >= 2 && active > sources)
    active = sources;
  if (active < 1)
    active = 1;
  if (active > max_workers)
    active = max_workers;
  return active;
}

// Workers to wake at the start of this block. Node count says how many the
// graph could use if every node were heavy; most nodes are not (a bus, a gain,
// a meter), so once costs are measured the count comes from the work itself.
// A graph with a few real DSP nodes then wakes one or two workers instead of
// all of them: woken threads that find nothing to run cost CPU, and a heavy
// node that lands on a thread that has just woken runs slower than on one
// that was already going.
static int choose_active_worker_count(LiveGraph *lg) {
  int limit = node_count_worker_limit(lg);
#if AUDIOGRAPH_CRITICAL_PATH_FIRST
  float factor = AUDIOGRAPH_WORK_THREADS_FACTOR;
  float grain_us = AUDIOGRAPH_WORK_GRAIN_US;
#ifdef AUDIOGRAPH_EXPERIMENTS
  if (experiment_work_threads_factor >= 0.0f)
    factor = experiment_work_threads_factor;
  if (experiment_work_grain_us >= 0.0f)
    grain_us = experiment_work_grain_us;
#endif
  if (limit > 1 && factor > 0.0f && lg->sched.full_hold == 0 &&
      lg->sched.work_critical > 0.0f) {
    // The recent peak, not the smoothed sum: a block where the voices all
    // sound must not be met with the workers a quiet one needed.
    const float total = lg->sched.work_peak > lg->sched.work_total
                            ? lg->sched.work_peak
                            : lg->sched.work_total;
    float threads = factor * total / lg->sched.work_critical;
    if (grain_us > 0.0f) {
      const float by_grain = total / (grain_us * cost_ticks_per_us());
      if (by_grain < threads)
        threads = by_grain;
    }
    if (threads < (float)limit) {
      int workers = (int)threads; // ceil(threads) - 1, the callback being one
      if ((float)workers == threads)
        workers--;
      if (workers < 1)
        workers = 1;
      limit = workers;
    }
  }
#endif
  return limit;
}

static void init_pending_and_seed(LiveGraph *lg) {
  // Rebuild cache if topology changed
  if (lg->sched.dirty) {
    rebuild_scheduling_cache(lg);
  }

  // Properly reset/drain the ready queue and any stale semaphore signals before
  // publishing this block's work.
  rq_reset(lg->sched.readyQueue);

  // Reset pending counts to indegree for all active nodes
  // This is O(n) but uses relaxed stores which are fast
  // Workers will use atomic decrements on these values
  reset_pending_counts(lg);
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  memset(lg->sched.completed_this_block, 0,
         (size_t)lg->node_count * sizeof(bool));
#endif

  // Memory barrier to ensure all pending stores are visible before workers start
  atomic_thread_fence(memory_order_release);

#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  atomic_store_explicit(&g_completed_jobs, 0, memory_order_release);
  atomic_store_explicit(&g_completion_seq, 0, memory_order_release);
  for (int i = 0; i < COMPLETION_LOG_CAPACITY; i++) {
    atomic_store_explicit(&g_completion_log_nodes[i], -1, memory_order_relaxed);
    atomic_store_explicit(&g_completion_log_seq[i], 0, memory_order_relaxed);
  }
#endif

  atomic_store_explicit(&lg->sched.jobsInFlight, lg->sched.cached_total_jobs,
                        memory_order_release);

  // Sources are not queued: threads claim them from source_nodes directly
  // (next_source_node). Queueing them cost the callback 2000 pushes before
  // any worker could start on the widest benchmark graph, and the workers as
  // many pops; claiming from the list made that graph 25% faster at 8 threads
  // and cut its CPU by a third. The claim size is set once the worker count
  // is known, before any thread can claim.
  atomic_store_explicit(&lg->sched.source_cursor, 0, memory_order_relaxed);
}

bool detect_cycle(LiveGraph *lg) {
  // Use cached result if available
  if (!lg->sched.dirty) {
    return lg->sched.has_cycle;
  }
  // Fallback to full computation (shouldn't happen in hot path)
  int reachable = 0, zero_in = 0;
  for (int i = 0; i < lg->node_count; i++) {
    if (atomic_load_explicit(&lg->sched.pending[i], memory_order_relaxed) < 0)
      continue; // orphan/deleted
    reachable++;
    if (lg->sched.indegree[i] == 0 && node_has_any_output_connected(lg, i))
      zero_in++;
  }
  return (reachable > 0 && zero_in == 0);
}

// Call at the end of process_live_block (after all work done)
static void drain_retire_list(LiveGraph *lg) {
  for (int i = 0; i < lg->retire.count; i++) {
    lg->retire.list[i].deleter(lg->retire.list[i].ptr);
  }
  lg->retire.count = 0;
}

static void update_watched_node_states(LiveGraph *lg);

static void process_live_block_internal(LiveGraph *lg, int nframes, bool update_watch) {
  engine_drain_work_session();
  lg->render_pass++; // silence declarations are per pass
  lg->render_nframes = nframes;
  graph_profile_begin(lg, nframes);

#if !AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
  // No worker will join this block (none running, or the graph is too small
  // to be worth waking them): run the precomputed serial plan and skip the
  // scheduler entirely.
  if (lg->sched.dirty)
    rebuild_scheduling_cache(lg);
  if (lg->sched.order_count > 0 && node_count_worker_limit(lg) == 0) {
    atomic_store_explicit(&g_engine.activeWorkerLimit, 0, memory_order_release);
    const int32_t *order = lg->sched.order;
    const int count = lg->sched.order_count;
#ifdef __linux__
    int callback_policy =
        atomic_load_explicit(&g_engine.callbackPolicy, memory_order_relaxed);
#endif
    for (int i = 0; i < count; i++) {
      bind_and_run_live(lg, order[i], nframes);
#ifdef __linux__
      checkpoint_rtkit_cpu_budget(callback_policy);
#endif
    }
    goto finish;
  }
#endif

  // Initialize pending counts and seed ready queue
  init_pending_and_seed(lg);

  // Check for cycles that would cause silent deadlocks
  if (detect_cycle(lg)) {
    atomic_store_explicit(&lg->sched.jobsInFlight, 0, memory_order_release);
    rq_reset(lg->sched.readyQueue);

    // Clear output buffer to silence
    if (lg->dac_node_id >= 0 && lg->nodes[lg->dac_node_id].inEdgeId) {
      int master_edge_id = lg->nodes[lg->dac_node_id].inEdgeId[0];
      if (master_edge_id >= 0 && master_edge_id < lg->edge_capacity &&
          lg->edges[master_edge_id].buf != NULL) {
        memset(lg->edges[master_edge_id].buf, 0, nframes * sizeof(float));
      }
    }
    if (update_watch)
      update_watched_node_states(lg);
    graph_profile_end(lg);
    return;
  }

  // check if no work to be done
  if (atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire) <= 0) {
    if (update_watch)
      update_watched_node_states(lg);
    graph_profile_end(lg);
    return;
  }

#if AUDIOGRAPH_CRITICAL_PATH_FIRST
  begin_block_priorities(lg);
#endif
  int active_workers = choose_active_worker_count(lg);
  atomic_store_explicit(&g_engine.activeWorkerLimit, active_workers,
                        memory_order_release);
  {
    // Claim size. A claimed source cannot be taken by anyone else, so with
    // few sources each heading a long chain (64 tracks, say) a thread holding
    // two leaves an idle thread nothing to do: claims of 2 measured 3% slower
    // at 4 threads. Only claim several when sources are plentiful, where the
    // cost is threads meeting at the cursor instead.
    int chunk = lg->sched.source_count / (32 * (active_workers + 1));
    lg->sched.source_chunk = chunk < 1 ? 1 : chunk > 16 ? 16 : chunk;
  }

  if (active_workers > 0) {
    // Publish session frames and graph
    atomic_store_explicit(&g_engine.sessionFrames, nframes,
                          memory_order_release);
    atomic_store_explicit(&g_engine.workSession, lg, memory_order_relaxed);
    assert(atomic_load_explicit(&g_engine.sessionUsers, memory_order_relaxed) == SESSION_CLOSED);
    atomic_store_explicit(&g_engine.sessionUsers, 0, memory_order_release);

    // wake workers (profile slot 0 records the broadcast moment)
    graph_profile_worker_join(0);
    pthread_mutex_lock(&g_engine.sess_mtx);
    pthread_cond_broadcast(&g_engine.sess_cv);
    pthread_mutex_unlock(&g_engine.sess_mtx);

    // Audio thread helps do some work
    int32_t nid;
    int empty_spins = 0;
    int polls_since_park = 0;
    int park_after = AUDIOGRAPH_CALLBACK_FIRST_EMPTY_SPINS;
    uint64_t stalled_empty_since_ns = 0;
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
    bool stall_logged = false;
    struct timespec wait_started;
    clock_gettime(CLOCK_MONOTONIC, &wait_started);
#endif
    int src_next = 0, src_end = 0; // the callback's claim on the source list
    // Fewer workers than the graph's shape allows: watch the clock, and if
    // the block runs long (costs are stale, e.g. playback just started) wake
    // the rest now rather than finish it short-handed.
    const int worker_limit = node_count_worker_limit(lg);
    uint64_t escalate_at_ns = 0;
    if (active_workers < worker_limit) {
      const uint64_t rate =
          g_engine.sampleRate > 0 ? (uint64_t)g_engine.sampleRate : 48000u;
      escalate_at_ns = nsec_now() + (uint64_t)nframes * 10000000ull *
                                        AUDIOGRAPH_WORK_ESCALATE_PERCENT / rate;
    }
    while (atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire) > 0) {
      if (escalate_at_ns != 0 && nsec_now() >= escalate_at_ns) {
        escalate_at_ns = 0;
        atomic_store_explicit(&g_engine.activeWorkerLimit, worker_limit,
                              memory_order_release);
        pthread_mutex_lock(&g_engine.sess_mtx);
        pthread_cond_broadcast(&g_engine.sess_cv);
        pthread_mutex_unlock(&g_engine.sess_mtx);
        lg->sched.full_hold = AUDIOGRAPH_WORK_HOLD_BLOCKS;
        lg->sched.cost_block = 0; // time the next blocks again
      }
#if AUDIOGRAPH_CRITICAL_PATH_FIRST
      if ((src_next < src_end &&
           next_source_node(lg, &src_next, &src_end, &nid)) ||
          rq_try_pop(lg->sched.readyQueue, &nid) ||
          next_source_node(lg, &src_next, &src_end, &nid)) {
#else
      if (next_source_node(lg, &src_next, &src_end, &nid) ||
          rq_try_pop(lg->sched.readyQueue, &nid)) {
#endif
        if (!try_execute_ready_node(lg, nid, nframes)) {
          continue;
        }
        empty_spins = 0; // Reset on successful work
        polls_since_park = 0;
        park_after = AUDIOGRAPH_CALLBACK_FIRST_EMPTY_SPINS;
        stalled_empty_since_ns = 0;
#ifdef __linux__
        int callback_policy = atomic_load_explicit(
            &g_engine.callbackPolicy, memory_order_relaxed);
        checkpoint_rtkit_cpu_budget(callback_policy);
#endif
      } else {
        // Queue empty but work in flight - workers processing
        // Check again if work completed (avoids unnecessary spins)
        if (atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire) == 0)
          break;
        cpu_relax();
        // Help with bursts first, then park briefly. Publication or completion
        // wakes this wait; it does not depend only on the timeout for progress.
        if (AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US > 0 &&
            ++polls_since_park >= park_after) {
          rq_wait_for_work(lg->sched.readyQueue, AUDIOGRAPH_CALLBACK_WAIT_TIMEOUT_US);
          polls_since_park = 0;
          park_after = AUDIOGRAPH_CALLBACK_EMPTY_SPINS;
        }
        if (++empty_spins > 4096) {
          empty_spins = 0;
#ifdef __linux__
          int callback_policy = atomic_load_explicit(
              &g_engine.callbackPolicy, memory_order_relaxed);
          checkpoint_rtkit_cpu_budget(callback_policy);
#endif
          int active_jobs =
              atomic_load_explicit(&g_active_job_count, memory_order_acquire);
          if (active_jobs > 0) {
            stalled_empty_since_ns = 0;
          } else {
            uint64_t now_ns = nsec_now();
            if (stalled_empty_since_ns == 0) {
              stalled_empty_since_ns = now_ns;
            } else if (now_ns - stalled_empty_since_ns >=
                       AUDIOGRAPH_STALL_RECOVERY_TIMEOUT_NS) {
              int jobs =
                  atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire);
              int qlen =
                  atomic_load_explicit(&lg->sched.readyQueue->qlen, memory_order_acquire);
              uint64_t recovery = atomic_fetch_add_explicit(
                                      &g_stall_recovery_count, 1,
                                      memory_order_acq_rel) +
                                  1;
              fprintf(stderr,
                      "[audiograph] STALL RECOVERY #%llu: no active/ready jobs, jobsInFlight=%d readyQ=%d node_count=%d source_count=%d cached_total_jobs=%d dirty=%d\n",
                      (unsigned long long)recovery, jobs, qlen, lg->node_count,
                      lg->sched.source_count, lg->sched.cached_total_jobs,
                      lg->sched.dirty ? 1 : 0);
              atomic_store_explicit(&lg->sched.jobsInFlight, 0,
                                    memory_order_release);
              break;
            }
          }
        }
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
        if (!stall_logged) {
          struct timespec now;
          clock_gettime(CLOCK_MONOTONIC, &now);
          long waited_ms =
              (now.tv_sec - wait_started.tv_sec) * 1000L +
              (now.tv_nsec - wait_started.tv_nsec) / 1000000L;
          if (waited_ms >= 10) {
            int jobs = atomic_load_explicit(&lg->sched.jobsInFlight, memory_order_acquire);
            int qlen = atomic_load_explicit(&lg->sched.readyQueue->qlen, memory_order_acquire);
            SchedulingCounts recounted =
                recount_scheduling_counts(lg, /*dump_nodes=*/true, "stall");
            fprintf(stderr,
                    "[audiograph] process_live_block stall: waited=%ldms jobsInFlight=%d readyQ=%d node_count=%d source_count=%d cached_total_jobs=%d recounted_total_jobs=%d recounted_source_count=%d dirty=%d\n",
                    waited_ms, jobs, qlen, lg->node_count, lg->sched.source_count,
                    lg->sched.cached_total_jobs, recounted.total_jobs,
                    recounted.source_count, lg->sched.dirty ? 1 : 0);
            dump_ready_queue_state(lg);
            dump_cached_source_nodes(lg);
            dump_stalled_nodes(lg);
            dump_inflight_nodes(lg);
            dump_completion_log(lg);
            stall_logged = true;

            // STALL RECOVERY: Force jobsInFlight to 0 so the audio callback
            // can return and the next block can start fresh. Without this,
            // a single accounting bug causes permanent audio death.
            fprintf(stderr,
                    "[audiograph] STALL RECOVERY: forcing jobsInFlight from %d to 0\n",
                    jobs);
            atomic_store_explicit(&lg->sched.jobsInFlight, 0, memory_order_release);
          }
        }
#endif
      }
    }

    // Paired with the release decrement in execute_and_fanout so downstream
    // consumers (DAC copy, watch snapshots, retire list) see completed node
    // writes from all worker threads.
    atomic_thread_fence(memory_order_acquire);

    close_work_session(lg);
  } else {
    // Single-thread fallback. No worker is in this block, so the stall
    // watchdog's active-job counter (two writes to a shared line per job in
    // try_execute_ready_node) has no reader; skip it unless diagnostics need
    // the claim it also performs.
    int32_t nid;
    int src_next = 0, src_end = 0;
    while (next_source_node(lg, &src_next, &src_end, &nid) ||
           rq_try_pop(lg->sched.readyQueue, &nid)) {
#if AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
      (void)try_execute_ready_node(lg, nid, nframes);
#else
      execute_and_fanout(lg, nid, nframes);
#endif
    }
  }

#if !AUDIOGRAPH_ENABLE_STALL_DIAGNOSTICS
finish:
#endif
  graph_profile_end(lg);
  drain_retire_list(lg);

  if (update_watch)
    update_watched_node_states(lg);
}

void process_live_block(LiveGraph *lg, int nframes) {
  process_live_block_internal(lg, nframes, true);
}

void live_expect_load_change(LiveGraph *lg) {
  if (!lg)
    return;
  lg->sched.full_hold = AUDIOGRAPH_WORK_EXPECT_HOLD_BLOCKS;
  lg->sched.cost_block = 0; // time the next blocks again
}

int find_live_output(LiveGraph *lg) {
  return lg->dac_node_id; // Simply return the DAC node - no searching needed
}

// ===================== Live Engine Implementation =====================
bool prepare_graph_for_render(LiveGraph *lg) {
  if (!lg || atomic_load_explicit(&lg->edit_batch_depth, memory_order_acquire) != 0)
    return false;
  // Before edits, like process_next_block.
  engine_drain_work_session();
  bool ok = apply_graph_edits(lg->graphEditQueue, lg);
  if (lg->sched.dirty)
    rebuild_invalid_io_caches(lg, lg->block_size);
  apply_params(lg);
  return ok;
}

void process_next_block(LiveGraph *lg, float *output_buffer, int nframes) {
  if (!lg || !output_buffer || nframes <= 0) {
    // Clear output buffer if invalid input
    if (output_buffer && nframes > 0) {
      memset(output_buffer, 0,
             (size_t)nframes * (size_t)lg->num_channels * sizeof(float));
    }
    return;
  }

  // Before edits: they may free what the last block's workers still hold.
  engine_drain_work_session();

  int before_node_count = lg->node_count;
  int before_cached_jobs = lg->sched.cached_total_jobs;
  int before_source_count = lg->sched.source_count;
  bool before_dirty = lg->sched.dirty;
  bool edits_ok = true;
  bool topology_event = false;

  if (atomic_load_explicit(&lg->edit_batch_depth, memory_order_acquire) == 0) {
    edits_ok = apply_graph_edits(lg->graphEditQueue, lg);
    topology_event = !edits_ok || before_node_count != lg->node_count ||
                     before_cached_jobs != lg->sched.cached_total_jobs ||
                     before_source_count != lg->sched.source_count ||
                     before_dirty != lg->sched.dirty;
    if (lg->sched.dirty) {
      rebuild_invalid_io_caches(lg, lg->block_size);
    }
  }

  apply_params(lg);
  (void)drain_block_events_for_callback(lg, nframes);
  uint64_t block_serial =
      atomic_fetch_add_explicit(&lg->block_event_serial, 1, memory_order_acq_rel);

  // Process in slices if callback frames exceed internal block size.
  int remaining = nframes;
  int out_offset = 0; // in frames
  int event_index = 0;
  while (remaining > 0) {
    int slice = remaining;
    if (slice > lg->block_size)
      slice = lg->block_size;

    begin_event_slice_for_nodes(lg, block_serial, out_offset, slice);
    event_index = deliver_block_events_for_slice(lg, event_index, out_offset, slice);

    process_live_block_internal(lg, slice, false);

    // Get the DAC node (final output)
    int output_node = find_live_output(lg);

    if (output_node >= 0 && lg->nodes[output_node].nInputs > 0) {
      RTNode *dac = &lg->nodes[output_node];

      // Copy each channel from DAC inputs to interleaved output buffer
      for (int ch = 0; ch < lg->num_channels; ch++) {
        float *src = NULL;

        // Get the input edge for this channel
        if (ch < dac->nInputs) {
          int edge_id = dac->inEdgeId[ch];
          if (edge_id >= 0 && edge_id < lg->edge_capacity) {
            src = lg->edges[edge_id].buf;
          }
        }

        // Interleave this channel into the output buffer with offset
        float *dst = output_buffer +
                     ((size_t)out_offset * (size_t)lg->num_channels) + ch;
        if (src) {
          for (int i = 0; i < slice; i++) {
            dst[i * lg->num_channels] = src[i];
          }
        } else {
          for (int i = 0; i < slice; i++) {
            dst[i * lg->num_channels] = 0.0f;
          }
        }
      }
    } else {
      // No output node - silence for this slice
      for (int i = 0; i < slice; i++) {
        for (int ch = 0; ch < lg->num_channels; ch++) {
          output_buffer[((size_t)out_offset + i) * (size_t)lg->num_channels +
                        ch] = 0.0f;
        }
      }
    }

    remaining -= slice;
    out_offset += slice;
  }

  graph_trace_log_block(lg, nframes,
                        graph_trace_peak(output_buffer, nframes, lg->num_channels),
                        topology_event, edits_ok);

  // Throttle watchlist snapshots in the audio render path. A full snapshot can
  // be expensive when many UI/polling operators are watched, and most consumers
  // don't need audio-block-rate state updates.
#if AUDIOGRAPH_WATCH_UPDATE_INTERVAL <= 1
  update_watched_node_states(lg);
#else
  uint32_t watch_tick = atomic_fetch_add_explicit(&lg->watch.update_counter, 1,
                                                  memory_order_relaxed);
  if ((watch_tick % AUDIOGRAPH_WATCH_UPDATE_INTERVAL) == 0) {
    update_watched_node_states(lg);
  }
#endif
}

static void update_watched_node_states(LiveGraph *lg) {
  if (!lg || lg->watch.count == 0) {
    return;
  }

  // This can be called from process_next_block(), so never block the audio
  // thread behind UI watchlist readers/writers and avoid per-callback mallocs.
  // Loaded sequencer projects can watch one pan meter plus many sampler voices
  // per track, so this must be comfortably above the common project size.
  enum { WATCH_STACK_CAP = 2048 };
  int watch_nodes_stack[WATCH_STACK_CAP];

  if (pthread_mutex_trylock(&lg->watch.mutex) != 0) {
    return;
  }

  int watch_count = lg->watch.count;
  if (watch_count > WATCH_STACK_CAP) {
    watch_count = WATCH_STACK_CAP;
  }
  if (watch_count <= 0) {
    pthread_mutex_unlock(&lg->watch.mutex);
    return;
  }

  memcpy(watch_nodes_stack, lg->watch.list, watch_count * sizeof(int));
  pthread_mutex_unlock(&lg->watch.mutex);

  if (pthread_rwlock_trywrlock(&lg->watch.lock) != 0) {
    return;
  }

  for (int i = 0; i < watch_count; i++) {
    int node_id = watch_nodes_stack[i];

    // Validate node_id and check if node exists
    if (node_id < 0 || node_id >= lg->node_count) {
      continue;
    }

    RTNode *node = &lg->nodes[node_id];
    if (!node->state || node->state_size == 0) {
      continue; // No state to copy
    }

    // Reuse existing snapshot buffer if size matches. Allocation only happens
    // when a watch is first added or a hot-swap changes state size.
    if (lg->watch.snapshots[node_id] &&
        lg->watch.sizes[node_id] == node->state_size) {
      memcpy(lg->watch.snapshots[node_id], node->state, node->state_size);
    } else {
      if (lg->watch.snapshots[node_id]) {
        free(lg->watch.snapshots[node_id]);
        lg->watch.snapshots[node_id] = NULL;
        lg->watch.sizes[node_id] = 0;
      }
      void *snapshot = malloc(node->state_size);
      if (snapshot) {
        memcpy(snapshot, node->state, node->state_size);
        lg->watch.snapshots[node_id] = snapshot;
        lg->watch.sizes[node_id] = node->state_size;
      }
    }
  }

  pthread_rwlock_unlock(&lg->watch.lock);
}
