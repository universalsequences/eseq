#ifndef GRAPH_ENGINE_H
#define GRAPH_ENGINE_H

#include "graph_types.h"

extern _Atomic uint64_t g_param_push_count;
extern _Atomic uint64_t g_param_push_fail_count;
extern _Atomic uint64_t g_block_event_push_count;
extern _Atomic uint64_t g_block_event_push_fail_count;

// Floats past block_size every edge (and per-node discard) buffer carries.
#define EDGE_BUFFER_PAD_FLOATS 64

// ===================== Runtime Graph Types =====================

// Live graph edge buffer
typedef struct {
  float *buf;   // size = block_size
  int refcount; // number of input ports consuming this signal
  bool in_use;
  int src_node;  // who writes this edge
  int src_port;  // which output port
  int next_free; // free-list link (-1 = end of list; only valid when !in_use)
  // Silence propagation (ap_set_output_silent): the render pass in which the
  // source kernel last declared this buffer all zeros. Silent this pass iff
  // it equals LiveGraph.render_pass; a kernel that never declares leaves it
  // stale, so nothing needs resetting. Equal to the previous pass means the
  // buffer still holds zeros (only its source writes it) over frames
  // 0..silent_frames; passes vary in length, so a shorter silent pass must
  // not vouch for the frames a longer one reads.
  uint64_t silent_pass;
  int silent_frames;
  // Declared lane shape (ap_set_output_shape): valid only in the render pass
  // equal to shape_pass, like silent_pass.
  uint64_t shape_pass;
  int shape;
} LiveEdge;

typedef struct RTNode {
  uint64_t logical_id; // stable ID for migration/params
  char *debug_name;
  NodeVTable vtable;
  void *state;       // aligned, preallocated
  size_t state_size; // size of allocated state for watch list copying
  int nInputs, nOutputs;

  // Port-based edge management
  int32_t
      *inEdgeId; // array[nInputs]: edge ID per input port (-1 if unconnected)
  int32_t *
      outEdgeId; // array[nOutputs]: edge ID per output port (-1 if unconnected)

  // For auto-sum: for each input port on this node, store an optional SUM node
  // id
  int32_t *fanin_sum_node_id; // array[nInputs]: SUM node ID per input port (-1
                              // if none)

  // === OPTIMIZATION: Pre-cached IO pointers ===
  // These are rebuilt only on topology changes, not every block
  // Eliminates per-block input/output loops in bind_and_run_live
  float **cached_inPtrs;   // Pre-resolved input buffer pointers
  float **cached_outPtrs;  // Pre-resolved output buffer pointers
  float *cached_inInline[MAX_IO];
  float *cached_outInline[MAX_IO];
  bool io_cache_valid;     // False if topology changed, needs rebuild
  // Private discard buffers for this node's unconnected outputs: one
  // (block_size + EDGE_BUFFER_PAD_FLOATS) run per unconnected port, in port
  // order, null_out_capacity runs. Reserved in the edit phase
  // (node_reserve_unconnected_outputs), never shrunk, never allocated by the
  // IO-cache rebuild. Unconnected ports never share a buffer with another
  // port or another node, so a host can read back an unrouted channel (DGen
  // probes / @amp) after process. NULL = none.
  float *null_out;
  int null_out_capacity;
  uint32_t io_generation;  // Bumped per IO rebuild; see ap_current_node_io_generation
  // Bumped whenever a param or bulk state write changes this node's state
  // (apply_params, apply_write_node_state); a write of identical bits does
  // not count. See ap_current_node_state_writes.
  uint32_t state_writes;

  // Output meter: 0 = unmetered, otherwise (slot index + 1) into
  // LiveGraph.node_meters. Zeroed with the node, so a reused node id starts
  // unmetered. Written only by the audio thread (GE_SET_NODE_METER).
  int32_t meter_slot;

  // scheduling
  int32_t *succ; // successor node indices
  int succCount; // number of nodes that depend on this node's output
} RTNode;

typedef struct {
  float *buffer;
  int size;
  int channel_count;
} BufferDesc;

// Per-node output meter. A fixed table that is never reallocated, so the UI
// reads it lock-free while the graph grows. The audio thread max-accumulates
// the absolute peak of the node's first two outputs (float bits; non-negative
// floats order the same as their bit patterns) and counts metered blocks; the
// reader exchanges the peaks back to zero, so each read sees everything since
// the previous one and applies its own ballistics.
#define AP_NODE_METER_CAPACITY 256

typedef struct NodeMeterSlot {
  _Atomic int32_t node_id; // owning node, -1 = free (claimed by the UI side)
  _Atomic uint32_t peak_l_bits;
  _Atomic uint32_t peak_r_bits;
  _Atomic uint32_t blocks; // metered blocks run; stalls when the node is gone
} NodeMeterSlot;

// ===================== Live Editing System =====================

typedef struct RetireEntry {
  void *ptr;
  void (*deleter)(void *); // e.g., free; or custom
} RetireEntry;

typedef struct LiveGraph {
  // --- Node & edge storage ---
  RTNode *nodes;
  uint64_t render_pass; // bumped per process_live_block_internal (silence)
  int render_nframes;   // that pass's frame count
  BufferDesc *buffers;
  int node_count, node_capacity, buffer_count, buffer_capacity;
  LiveEdge *edges;
  int edge_capacity;
  int edge_free_head; // head of free-list threading through LiveEdge.next_free
  int block_size;
  float *silence_buf;  // zero buffer for unconnected inputs
  float *scratch_null; // throwaway buffer for unconnected outputs

  // --- DAG scheduling ---
  struct {
    atomic_int *pending;   // per-node remaining-predecessor count (reset each block)
    int *indegree;         // maintained incrementally at edit time
    bool *is_orphaned;     // nodes unreachable from DAC
    ReadyQ *readyQueue;
    // Written by whichever thread finishes a chain of nodes; everything around
    // it is read by every thread for every node. Padded on both sides so those
    // writes do not keep evicting the read-mostly fields from other cores.
    char _pad_before_jobs[AG_CACHE_LINE];
    _Atomic int jobsInFlight;
    char _pad_after_jobs[AG_CACHE_LINE];
    int32_t *source_nodes; // cached source node IDs (indegree=0, has outputs)
    int source_count;
    int source_capacity;
    // Sources are handed out straight from source_nodes: a thread claims the
    // next source_chunk of them by advancing this cursor. >= source_count
    // means none left. Written only while sources remain, then read-only for
    // the rest of the block.
    int source_chunk;
    char _pad_before_cursor[AG_CACHE_LINE];
    _Atomic int source_cursor;
    char _pad_after_cursor[AG_CACHE_LINE];
    // Serial plan: every scheduled node in a valid execution order, rebuilt
    // with the cache. order_count <= 0 means "no plan, use the ready queue".
    // Sized node_capacity and grown with the other per-node arrays.
    int32_t *order;
    int order_count;
    // What each node's pending count starts a block at: its indegree, or -1
    // if it is deleted or orphaned and must never run. Rebuilt with the cache
    // (the job count and source list already depend on the same facts), so the
    // per-block reset is one pass over this array instead of reading every
    // node record. Sized node_capacity; valid for the first
    // pending_init_count nodes (the node count at the last rebuild).
    int32_t *pending_init;
    int pending_init_count;
    // Critical-path-first scheduling (see update_node_priorities). node_cost
    // is each node's measured run time in clock ticks, smoothed; node_priority
    // is the cost of the longest chain from the node to the end of the graph.
    // Both are sized node_capacity. node_cost is written by whichever thread
    // runs the node, on measured blocks only; node_priority and the flags are
    // written by the audio thread between blocks.
    float *node_cost;
    float *node_priority;
    int32_t *source_scratch; // node_capacity; where the source list is re-sorted
    uint32_t cost_block;     // blocks through the ready queue since the last rebuild
    bool cost_measuring;     // nodes are being timed during this block
    bool priority_stale;     // costs or topology changed since priorities were set
    // Worker count from measured work (see choose_active_worker_count), in
    // cost_clock ticks, set with the priorities: the sum of every node's
    // smoothed cost and the longest chain. full_hold counts blocks still to
    // run with the node-count limit, after a block ran long with fewer
    // workers or the host called live_expect_load_change.
    float work_total;
    float work_critical;
    // Recent peak of work_total. The costs follow a voice down as soon as it
    // goes quiet; the worker count must not.
    float work_peak;
    uint32_t work_peak_age; // measured blocks since one came near the peak
    uint32_t full_hold;
    int cached_total_jobs;
    bool has_cycle;
    bool dirty;            // true when topology changed, triggers cache rebuild
    bool *completed_this_block; // per-node flag: set at completion site, cleared at block start
  } sched;

  ParamRing *params;
  BlockEventRing *block_events;
  GraphBlockEvent *block_event_scratch;
  GraphBlockEvent *block_event_sort_scratch;
  int block_event_scratch_capacity;
  int block_event_scratch_count;
  _Atomic uint64_t block_event_serial;
  // Delivery failures are graph-local so strict offline drivers can reject a
  // partial render without depending on logs or another graph's counters.
  _Atomic uint64_t block_event_delivery_failures;
  _Atomic uint64_t control_submission_failures;
  _Atomic uint64_t graph_edit_delivery_failures;

  int dac_node_id;
  int num_channels;
  const char *label;
  GraphEditQueue *graphEditQueue;

  // --- Deferred cleanup (drained once per block) ---
  struct {
    RetireEntry *list;
    int count;
    int capacity;
  } retire;

  // --- Failed operation tracking ---
  uint64_t *failed_ids;
  int failed_ids_count;
  int failed_ids_capacity;

  _Atomic int next_node_id;
  _Atomic int next_buffer_id;
  _Atomic int edit_batch_depth;
  _Atomic uint64_t active_edit_batch_serial;
  _Atomic uint64_t next_edit_batch_serial;
  _Atomic uint64_t committed_edit_batch_serial;
  // Highest committed batch fully consumed by apply_graph_edits on the audio
  // thread. Producers use this as an explicit reclamation fence for resources
  // referenced by nodes removed in an earlier batch.
  _Atomic uint64_t applied_edit_batch_serial;

  // --- Watch list & state monitoring ---
  struct {
    int *list;
    int count;
    int capacity;
    _Atomic uint32_t update_counter;
    pthread_mutex_t mutex;
    void **snapshots;        // state copies indexed by node_id
    size_t *sizes;           // state sizes indexed by node_id
    pthread_rwlock_t lock;
  } watch;

  NodeMeterSlot *node_meters; // [AP_NODE_METER_CAPACITY], see NodeMeterSlot

} LiveGraph;

// ===================== Worker Pool / Engine =====================

typedef struct Engine {
  pthread_t *threads;
  int workerCount; // maximum worker count started by host
  _Atomic int activeWorkerLimit; // adaptive per-block worker count (0..workerCount)
  _Atomic int runFlag; // 1 = running, 0 = shutdown

  _Atomic(LiveGraph *) workSession; // published at block start, NULL after
  _Atomic int sessionFrames;        // number of frames for current block
  // Closed bit plus worker reference count. A worker must acquire a reference
  // before reading workSession or any graph data. The render owner closes the
  // gate and waits for all references before reusing or destroying the graph.
  _Atomic uint32_t sessionUsers;

  // Block-start wake mechanism
  pthread_mutex_t sess_mtx; // protects sess_cv wait/signal
  pthread_cond_t sess_cv;   // workers sleep here between blocks

  int sampleRate;
  int blockSize;

  // Optional: Audio Workgroup token for co-scheduling (Apple-only usage)
  // Stored as opaque pointer to avoid hard dependency in public header.
  _Atomic(void *) oswg;          // os_workgroup_t when available
  _Atomic int oswg_join_pending; // set to 1 to wake workers for workgroup join
  _Atomic int oswg_join_remaining; // count of workers that need to see the flag
  _Atomic int oswg_version;      // incremented on each workgroup change for re-join detection
  _Atomic int *workerWorkgroupErrors; // join result for each acknowledged worker
  _Atomic int rt_log; // enable lightweight debug prints from workers
  _Atomic int graph_log; // enable per-block audiograph scheduler/output trace
  _Atomic int rt_scheduling; // apply the platform realtime worker policy
  _Atomic int rt_priority; // SCHED_FIFO priority on Linux

  // Actual scheduling observed after each Linux thread's promotion attempt.
  // Per-worker slots let the public snapshot detect a partial/mixed outcome.
  _Atomic int *workerPolicies;
  _Atomic int *workerPriorities;
  _Atomic int workerStartupCount;
  pthread_mutex_t workerStartupMtx;
  pthread_cond_t workerStartupCv;
  _Atomic int callbackPolicy;
  _Atomic int callbackPriority;
  _Atomic int callbackReported;
} Engine;

// `worker_policy` and `callback_policy` are native pthread_getschedparam policy
// values (SCHED_OTHER/SCHED_FIFO/SCHED_RR). Keeping the achieved native policy
// makes this API able to report an rtkit SCHED_RR grant as well as direct FIFO.
#define ENGINE_SCHED_POLICY_UNKNOWN (-1)
#define ENGINE_SCHED_POLICY_MIXED (-2)
#define ENGINE_SCHED_PRIORITY_MIXED (-1)
typedef struct EngineRtStatus {
  int worker_count;
  int workers_reported;
  int worker_policy;
  int worker_priority;
  int callback_reported;
  int callback_policy;
  int callback_priority;
} EngineRtStatus;

void engine_start_workers(int workers);
// Stop rendering before stopping the pool. Completed render calls have already
// released all worker graph references, so their graphs may be destroyed while
// the pool remains alive. Pool lifecycle calls are serialized by the host.
void engine_stop_workers(void);
// Blocks until no worker still references the last rendered graph. RENDER
// THREAD ONLY: it clears the session the render thread publishes. The engine
// calls it itself before each block.
void engine_drain_work_session(void);
// The same wait for one graph, safe from any thread while that graph is not
// being rendered: used before the graph is freed. It leaves the session alone
// if the render thread has since moved on to another graph.
void engine_drain_work_session_for(LiveGraph *lg);

// A deleted node slot: no process function and no ports.
static inline bool node_is_deleted(const RTNode *node) {
  return node && node->vtable.process == NULL && node->nInputs == 0 &&
         node->nOutputs == 0;
}
void apply_params(LiveGraph *g);

// Optional: supply an OS Workgroup object
// (kAudioOutputUnitProperty_OSWorkgroup) Pass the os_workgroup_t you obtained
// from the audio unit. No-ops on platforms without OS Workgroup support.
void engine_set_os_workgroup(void *oswg);
void engine_clear_os_workgroup(void);
// Control-thread-only snapshots. Pool lifecycle and binding calls must be
// serialized by the host. Binding retains its own reference and synchronously
// waits for every worker to leave/join before releasing the previous group.
typedef struct EngineWorkgroupStatus {
  int supported;
  int assigned;
  int generation;
  int worker_count;
  int joined_workers;
  int failed_workers;
  int pending_workers;
  int first_error;
} EngineWorkgroupStatus;
void engine_get_workgroup_status(EngineWorkgroupStatus *status);
void engine_release_os_workgroup(void *oswg);

// Enable or disable minimal worker join logging (off by default).
void engine_enable_rt_logging(int enable);
void engine_enable_graph_logging(int enable);

// Enable/disable platform realtime scheduling for workers. macOS uses Mach
// time constraints; Linux uses SCHED_FIFO.
void engine_enable_rt_scheduling(int enable);
void engine_set_rt_priority(int priority);
void engine_get_rt_status(EngineRtStatus *status);
#ifdef __linux__
typedef int (*EngineRtKitWorkerHook)(pid_t tid, int requested_priority);
typedef int (*EngineRtKitCallbackHook)(pid_t tid, int requested_priority);
// Optional host hooks. Null preserves the standalone C engine's graceful
// SCHED_OTHER fallback without introducing a D-Bus or Rust link dependency.
void engine_set_rtkit_hooks(EngineRtKitWorkerHook worker_hook,
                            EngineRtKitCallbackHook callback_hook);
#endif

// Promote the calling thread to realtime scheduling. Intended for the audio
// callback thread, which drives each block and helps drain the graph: on
// Linux it gets SCHED_FIFO at the configured rt priority + 1 so it outranks
// the workers it feeds. No-op on Apple (CoreAudio already delivers the
// callback on a realtime thread) and when rt scheduling is disabled; a
// permission failure is published to the non-RT Rust RealtimeKit helper; the
// thread continues at normal priority if that fallback is unavailable.
void engine_promote_current_thread_rt(void);
#ifdef __linux__
// Called by the RealtimeKit helper after its asynchronous callback-thread
// request, to publish the native policy observed for that Linux TID.
void engine_record_rtkit_callback_result(pid_t tid);
#endif
bool push_block_event(LiveGraph *lg, GraphBlockEvent event);
uint64_t graph_block_event_delivery_failures(const LiveGraph *lg);
uint64_t graph_control_submission_failures(const LiveGraph *lg);
uint64_t graph_edit_delivery_failures(const LiveGraph *lg);
// Exclusive render ownership required, as for process_next_block. Applies
// committed edits and ordinary parameters without advancing any DSP state.
bool prepare_graph_for_render(LiveGraph *lg);

// ===================== Live Graph Operations =====================

LiveGraph *create_live_graph(int initial_capacity, int block_size,
                             const char *label, int num_channels);
void destroy_live_graph(LiveGraph *lg);
// Per-node discard buffers for unconnected outputs (see RTNode.null_out).
bool node_reserve_null_outputs(LiveGraph *lg, RTNode *node, int ports);
bool node_reserve_unconnected_outputs(LiveGraph *lg, RTNode *node);
void node_free_null_outputs(RTNode *node);
bool node_output_is_null(const LiveGraph *lg, const RTNode *node,
                         const float *buf);
const float *ap_debug_node_null_outputs(LiveGraph *lg, int node_id,
                                        int *capacity);
int apply_add_node(LiveGraph *lg, NodeVTable vtable, size_t state_size,
                   uint64_t logical_id, const char *name, int nInputs,
                   int nOutputs, const void *initial_state);

int live_add_oscillator(LiveGraph *lg, float freq_hz, const char *name);
int live_add_gain(LiveGraph *lg, float gain_value, const char *name);
int live_add_number(LiveGraph *lg, float value, const char *name);
int live_add_mixer2(LiveGraph *lg, const char *name);
int live_add_mixer8(LiveGraph *lg, const char *name);
int live_add_sum(LiveGraph *lg, const char *name, int nInputs);
bool apply_connect(LiveGraph *lg, int src_node, int src_port, int dst_node,
                   int dst_port);
bool apply_disconnect(LiveGraph *lg, int src_node, int src_port, int dst_node,
                      int dst_port);
bool apply_delete_node(LiveGraph *lg, int node_id);
void process_live_block(LiveGraph *lg, int nframes);

// ===================== Queue-based API (Pre-allocated IDs)
// =====================
int add_node(LiveGraph *lg, NodeVTable vtable, size_t state_size,
             const char *name, int nInputs, int nOutputs,
             const void *initial_state, size_t initial_state_size);
int add_gain_node(LiveGraph *lg, float gain_value, const char *name);
bool delete_node(LiveGraph *lg, int node_id);
bool graph_connect(LiveGraph *lg, int src_node, int src_port, int dst_node,
                   int dst_port);
void begin_graph_edit_batch(LiveGraph *lg);
void end_graph_edit_batch(LiveGraph *lg);
uint32_t graph_edit_queue_available(const LiveGraph *lg);
uint64_t graph_edit_current_batch_serial(const LiveGraph *lg);
uint64_t graph_edit_applied_batch_serial(const LiveGraph *lg);
bool graph_disconnect(LiveGraph *lg, int src_node, int src_port, int dst_node,
                      int dst_port);

bool hot_swap_node(LiveGraph *lg, int node_id, NodeVTable vt, size_t state_size,
                   int nin, int nout, bool xfade,
                   void (*migrate)(void *, void *), const void *initial_state,
                   size_t initial_state_size);

bool replace_keep_edges(LiveGraph *lg, int node_id, NodeVTable vt,
                        size_t state_size, int nin, int nout, bool xfade,
                        void (*migrate)(void *, void *),
                        const void *initial_state, size_t initial_state_size);

bool is_failed_node(LiveGraph *lg, int node_id);
void add_failed_id(LiveGraph *lg, uint64_t logical_id);
int find_live_output(LiveGraph *lg);

// ===================== Live Engine Operations =====================

void process_next_block(LiveGraph *lg, float *output_buffer, int nframes);
// The host expects the next blocks to cost something different from the last
// ones (playback starting, a scene change). Costs measured before no longer
// say how many workers to wake, so the engine wakes all the graph's shape
// allows for a while and times the nodes again. Audio thread only, between
// blocks. Never needed for correctness: without it a block that runs long
// still wakes the rest of the workers part-way through.
void live_expect_load_change(LiveGraph *lg);
void retire_later(LiveGraph *lg, void *ptr, void (*deleter)(void *));

// ===================== Watch List API =====================

bool add_node_to_watchlist(LiveGraph *lg, int node_id);
bool remove_node_from_watchlist(LiveGraph *lg, int node_id);
void *get_node_state(LiveGraph *lg, int node_id, size_t *state_size);
bool get_node_state_into(LiveGraph *lg, int node_id, void *out,
                         size_t out_capacity, size_t *state_size);

void update_orphaned_status(LiveGraph *lg);

// ===================== Node Output Meter API =====================

// Claim a meter slot for node_id and ask the audio thread to meter it.
// Returns the slot index, or -1 when the table is full.
int graph_node_meter_attach(LiveGraph *lg, int node_id);
// Re-send the attach edit for an already claimed slot (node id reused or the
// edit was dropped). Idempotent.
bool graph_node_meter_reattach(LiveGraph *lg, int slot);
// Stop metering and release the slot.
bool graph_node_meter_detach(LiveGraph *lg, int slot);
// Take the peaks accumulated since the previous take (reset to zero) and the
// running metered-block count.
bool graph_node_meter_take(LiveGraph *lg, int slot, float *peak_l,
                           float *peak_r, uint32_t *blocks);

// ===================== Buffer API =====================

// Create a buffer with optional initial data. Pass NULL for source_data to create empty buffer.
// Returns buffer_id on success, -1 on failure.
int create_buffer(LiveGraph *lg, int size, int channel_count,
                  const float *source_data);

// Hot-swap buffer contents. Copies source_data into existing buffer.
// Returns true on success, false if buffer doesn't exist or on failure.
int hot_swap_buffer(LiveGraph *lg, int buffer_id, const float *source_data,
                    int size, int channel_count);

// Bulk-write a block of floats into a node's state memory at dest_offset
// (in floats). The write is queued and applied on the audio thread at a safe
// point, like other graph edits. source_data is copied (caller may free it).
// Returns true if the command was enqueued.
bool write_node_state(LiveGraph *lg, int node_id, size_t dest_offset,
                      const float *source_data, size_t count);

// ===================== VTable Creation Functions =====================

// ===================== Global Engine Instance =====================

extern Engine g_engine;
void initialize_engine(int block_size, int sample_rate);

// Allocate port arrays (inEdgeId, outEdgeId, fanin_sum_node_id) if not yet allocated.
bool ensure_port_arrays(RTNode *n);

// Allocate (or reuse from pool) an edge buffer; returns edge id or -1.
int alloc_edge(LiveGraph *lg);

#endif // GRAPH_ENGINE_H
