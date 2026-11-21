/*!
Raw FFI bindings to the C `audiograph` library.

Mirrors the C ABI (`NodeVTable`, `ParamMsg`, `GraphBlockEvent`, `BufferDesc`)
and declares the `extern "C"` surface for engine lifecycle, live-graph edits
(add/delete/connect, edit batches), node-state access, and block processing.
The few safe-ish wrappers here (`params_push_wrapper`, logging toggles) add
tracing and bool-to-int shims; everything else is used directly, and
unsafely, by the rest of the crate.
*/

use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};

/// Mirrors C `NodeVTable` — function pointers for a DSP node.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct NodeVTable {
    pub process: Option<
        unsafe extern "C" fn(
            inp: *const *mut f32,
            out: *const *mut f32,
            nframes: c_int,
            state: *mut c_void,
            buffers: *mut c_void,
        ),
    >,
    pub init: Option<
        unsafe extern "C" fn(
            state: *mut c_void,
            sample_rate: c_int,
            max_block: c_int,
            initial_state: *const c_void,
        ),
    >,
    pub reset: Option<unsafe extern "C" fn(state: *mut c_void)>,
    pub migrate: Option<unsafe extern "C" fn(new_state: *mut c_void, old_state: *const c_void)>,
    pub begin_event_slice: Option<
        unsafe extern "C" fn(
            state: *mut c_void,
            block_serial: u64,
            slice_start: c_int,
            slice_nframes: c_int,
        ),
    >,
    pub schedule_event:
        Option<unsafe extern "C" fn(state: *mut c_void, event: *const GraphBlockEvent) -> bool>,
}

impl Default for NodeVTable {
    fn default() -> Self {
        Self {
            process: None,
            init: None,
            reset: None,
            migrate: None,
            begin_event_slice: None,
            schedule_event: None,
        }
    }
}

/// Mirrors C `ParamMsg`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ParamMsg {
    pub idx: u64,
    pub logical_id: u64,
    pub fvalue: f32,
}

pub const GBE_AUX_CAP: usize = 32;
pub const GBE_NOTE_ON: u32 = 1;
pub const GBE_GATE_OFF: u32 = 2;
pub const GBE_PULSE: u32 = 3;
pub const GBE_PRESSURE: u32 = 4;
/// Atomic pressure, normalized pitch bend, and mod wheel update.
pub const GBE_EXPRESSION: u32 = 5;
/// A mixer-node parameter change: aux = [parameter index, finite value].
pub const GBE_MIXER_PARAM: u32 = 6;

/// Mirrors C `GraphBlockEvent`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct GraphBlockEvent {
    pub logical_id: u64,
    pub frame_offset: u32,
    pub sequence: u32,
    pub kind: u32,
    pub aux_count: u32,
    pub aux: [f32; GBE_AUX_CAP],
}

/// Mirrors C `BufferDesc`.
#[repr(C)]
pub struct BufferDesc {
    pub buffer: *mut f32,
    pub size: c_int,
    pub channel_count: c_int,
}

pub const ENGINE_SCHED_POLICY_UNKNOWN: c_int = -1;
pub const ENGINE_SCHED_POLICY_MIXED: c_int = -2;
pub const ENGINE_SCHED_PRIORITY_MIXED: c_int = -1;

/// Snapshot of the scheduling policy actually observed by audiograph threads.
/// Policy fields contain native `SCHED_*` values on Linux.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineRtStatus {
    pub worker_count: c_int,
    pub workers_reported: c_int,
    pub worker_policy: c_int,
    pub worker_priority: c_int,
    pub callback_reported: c_int,
    pub callback_policy: c_int,
    pub callback_priority: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "audio-experiments", derive(serde::Serialize))]
pub struct EngineWorkgroupStatus {
    pub supported: c_int,
    pub assigned: c_int,
    pub generation: c_int,
    pub worker_count: c_int,
    pub joined_workers: c_int,
    pub failed_workers: c_int,
    pub pending_workers: c_int,
    pub first_error: c_int,
}

/// Opaque handle — we only ever hold `*mut LiveGraph`.
#[repr(C)]
pub struct LiveGraph {
    _opaque: [u8; 0],
}

unsafe impl Send for LiveGraphPtr {}
unsafe impl Sync for LiveGraphPtr {}

/// Wrapper so we can send `*mut LiveGraph` across threads.
#[derive(Copy, Clone)]
pub struct LiveGraphPtr(pub *mut LiveGraph);

impl LiveGraphPtr {
    pub unsafe fn process_next_block(self, output_buffer: *mut f32, nframes: c_int) {
        process_next_block(self.0, output_buffer, nframes);
    }
}

#[cfg(test)]
pub fn initialize_engine_for_test(block_size: c_int, sample_rate: c_int) {
    static CONFIG: std::sync::OnceLock<(c_int, c_int)> = std::sync::OnceLock::new();
    let configured = CONFIG.get_or_init(|| {
        unsafe { initialize_engine(block_size, sample_rate) };
        (block_size, sample_rate)
    });
    assert_eq!(
        *configured,
        (block_size, sample_rate),
        "all audiograph tests in one process must share the engine configuration"
    );
}

extern "C" {
    // Engine lifecycle
    pub fn initialize_engine(block_size: c_int, sample_rate: c_int);
    pub fn engine_start_workers(workers: c_int);
    pub fn engine_stop_workers();
    #[allow(dead_code)]
    pub fn engine_set_os_workgroup(oswg: *mut c_void);
    pub fn engine_clear_os_workgroup();
    pub fn engine_get_workgroup_status(status: *mut EngineWorkgroupStatus);
    pub fn engine_release_os_workgroup(oswg: *mut c_void);
    pub fn engine_enable_rt_logging(enable: c_int);
    pub fn engine_enable_graph_logging(enable: c_int);
    pub fn engine_enable_rt_scheduling(enable: c_int);
    pub fn engine_set_rt_priority(priority: c_int);
    pub fn engine_get_rt_status(status: *mut EngineRtStatus);
    #[cfg(target_os = "linux")]
    pub fn engine_set_rtkit_hooks(
        worker_hook: Option<extern "C" fn(libc::pid_t, c_int) -> c_int>,
        callback_hook: Option<extern "C" fn(libc::pid_t, c_int) -> c_int>,
    );
    pub fn engine_promote_current_thread_rt();
    #[cfg(target_os = "linux")]
    pub fn engine_record_rtkit_callback_result(tid: libc::pid_t);
    pub fn debug_dump_graph(lg: *mut LiveGraph);

    // Graph lifecycle
    pub fn create_live_graph(
        initial_capacity: c_int,
        block_size: c_int,
        label: *const c_char,
        num_channels: c_int,
    ) -> *mut LiveGraph;
    pub fn destroy_live_graph(lg: *mut LiveGraph);

    // Queue-based node API
    pub fn add_node(
        lg: *mut LiveGraph,
        vtable: NodeVTable,
        state_size: usize,
        name: *const c_char,
        n_inputs: c_int,
        n_outputs: c_int,
        initial_state: *const c_void,
        initial_state_size: usize,
    ) -> c_int;
    pub fn add_gain_node(lg: *mut LiveGraph, gain_value: f32, name: *const c_char) -> c_int;

    // Connections
    pub fn graph_connect(
        lg: *mut LiveGraph,
        src_node: c_int,
        src_port: c_int,
        dst_node: c_int,
        dst_port: c_int,
    ) -> bool;
    pub fn begin_graph_edit_batch(lg: *mut LiveGraph);
    pub fn end_graph_edit_batch(lg: *mut LiveGraph);
    pub fn graph_edit_queue_available(lg: *const LiveGraph) -> u32;
    pub fn graph_edit_current_batch_serial(lg: *const LiveGraph) -> u64;
    pub fn graph_edit_applied_batch_serial(lg: *const LiveGraph) -> u64;

    // Buffer management
    pub fn create_buffer(
        lg: *mut LiveGraph,
        size: c_int,
        channel_count: c_int,
        source_data: *const f32,
    ) -> c_int;

    // Bulk-write a block of floats into a node's state memory at dest_offset
    // (in floats). Queued and applied on the audio thread at a block boundary;
    // source_data is copied internally, so the caller may free it immediately.
    pub fn write_node_state(
        lg: *mut LiveGraph,
        node_id: c_int,
        dest_offset: usize,
        source_data: *const f32,
        count: usize,
    ) -> bool;

    // Built-in node factories
    pub fn live_add_gain(lg: *mut LiveGraph, gain_value: f32, name: *const c_char) -> c_int;

    // Audio processing
    pub fn process_next_block(lg: *mut LiveGraph, output_buffer: *mut f32, nframes: c_int);
    /// Audio thread only, between blocks: the next blocks will not cost what
    /// the last ones did, so wake every worker and re-time the nodes.
    pub fn live_expect_load_change(lg: *mut LiveGraph);
    pub fn add_node_to_watchlist(lg: *mut LiveGraph, node_id: c_int) -> bool;
    pub fn remove_node_from_watchlist(lg: *mut LiveGraph, node_id: c_int) -> bool;
    pub fn get_node_state(
        lg: *mut LiveGraph,
        node_id: c_int,
        state_size: *mut usize,
    ) -> *mut c_void;
    pub fn get_node_state_into(
        lg: *mut LiveGraph,
        node_id: c_int,
        out: *mut c_void,
        out_capacity: usize,
        state_size: *mut usize,
    ) -> bool;

    // Node output meters: any node's first two outputs, peak-accumulated on
    // the audio thread into a fixed lock-free slot table (NodeMeterSlot).
    /// Claim a slot and start metering `node_id`; -1 when the table is full.
    pub fn graph_node_meter_attach(lg: *mut LiveGraph, node_id: c_int) -> c_int;
    /// Re-send the attach edit for a claimed slot (node id reused). Idempotent.
    pub fn graph_node_meter_reattach(lg: *mut LiveGraph, slot: c_int) -> bool;
    pub fn graph_node_meter_detach(lg: *mut LiveGraph, slot: c_int) -> bool;
    /// Peaks since the previous take (then reset) and the metered-block count.
    pub fn graph_node_meter_take(
        lg: *mut LiveGraph,
        slot: c_int,
        peak_l: *mut f32,
        peak_r: *mut f32,
        blocks: *mut u32,
    ) -> bool;

    // Wrapper for the static-inline params_push
    #[link_name = "params_push_wrapper"]
    fn params_push_wrapper_raw(lg: *mut LiveGraph, m: ParamMsg) -> bool;
    pub fn push_block_event(lg: *mut LiveGraph, event: GraphBlockEvent) -> bool;
    /// Monotonic graph-local count of events rejected during render delivery.
    /// Queue submission failures are reported separately by `push_block_event`.
    pub fn graph_block_event_delivery_failures(lg: *const LiveGraph) -> u64;
    /// Monotonic graph-local count of full parameter, block-event, or edit queues.
    pub fn graph_control_submission_failures(lg: *const LiveGraph) -> u64;
    pub fn graph_edit_delivery_failures(lg: *const LiveGraph) -> u64;
    /// Requires exclusive render ownership. Applies queued initialization
    /// without rendering, advancing DSP state, or consuming timed events.
    pub fn prepare_graph_for_render(lg: *mut LiveGraph) -> bool;

    // Disconnect
    pub fn graph_disconnect(
        lg: *mut LiveGraph,
        src_node: c_int,
        src_port: c_int,
        dst_node: c_int,
        dst_port: c_int,
    ) -> bool;

    // Delete
    pub fn delete_node(lg: *mut LiveGraph, node_id: c_int) -> bool;
    fn free(ptr: *mut c_void);
}

static PARAM_TRACE_COUNT: AtomicU64 = AtomicU64::new(0);

fn param_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("ESEQ_AUDIOGRAPH_PARAM_TRACE")
            .map(|value| {
                let value = value.trim();
                !value.is_empty() && value != "0"
            })
            .unwrap_or(false)
    })
}

pub unsafe fn params_push_wrapper(lg: *mut LiveGraph, m: ParamMsg) -> bool {
    if param_trace_enabled() {
        let count = PARAM_TRACE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "[audiograph-param] push={count} logical={} idx={} value={:.9}",
            m.logical_id, m.idx, m.fvalue
        );
    }
    params_push_wrapper_raw(lg, m)
}

#[allow(dead_code)]
pub unsafe fn set_os_workgroup(oswg: *mut c_void) {
    engine_set_os_workgroup(oswg);
}

pub unsafe fn clear_os_workgroup() {
    engine_clear_os_workgroup();
}

/// Control-thread snapshot; never call from an audio callback or DSP helper.
pub unsafe fn workgroup_status() -> EngineWorkgroupStatus {
    let mut status = EngineWorkgroupStatus::default();
    engine_get_workgroup_status(&mut status);
    status
}

pub unsafe fn free_c_ptr(ptr: *mut c_void) {
    free(ptr);
}

pub unsafe fn enable_rt_logging(enable: bool) {
    engine_enable_rt_logging(if enable { 1 } else { 0 });
}

pub unsafe fn enable_graph_logging(enable: bool) {
    engine_enable_graph_logging(if enable { 1 } else { 0 });
}

pub unsafe fn enable_rt_scheduling(enable: bool) {
    engine_enable_rt_scheduling(if enable { 1 } else { 0 });
}

pub unsafe fn set_rt_priority(priority: i32) {
    engine_set_rt_priority(priority);
}

pub unsafe fn rt_status() -> EngineRtStatus {
    let mut status = EngineRtStatus {
        worker_count: 0,
        workers_reported: 0,
        worker_policy: ENGINE_SCHED_POLICY_UNKNOWN,
        worker_priority: 0,
        callback_reported: 0,
        callback_policy: ENGINE_SCHED_POLICY_UNKNOWN,
        callback_priority: 0,
    };
    engine_get_rt_status(&mut status);
    status
}

#[cfg(target_os = "linux")]
fn scheduling_policy_name(policy: c_int) -> String {
    match policy {
        ENGINE_SCHED_POLICY_UNKNOWN => "unknown".to_string(),
        ENGINE_SCHED_POLICY_MIXED => "mixed".to_string(),
        libc::SCHED_OTHER => "SCHED_OTHER".to_string(),
        libc::SCHED_FIFO => "SCHED_FIFO".to_string(),
        libc::SCHED_RR => "SCHED_RR".to_string(),
        libc::SCHED_BATCH => "SCHED_BATCH".to_string(),
        libc::SCHED_IDLE => "SCHED_IDLE".to_string(),
        other => format!("policy {other}"),
    }
}

/// Human-readable achieved scheduling state. This deliberately formats native
/// policies rather than assuming FIFO, so a future rtkit SCHED_RR result is
/// reported without changing the status contract.
#[cfg(target_os = "linux")]
pub fn format_rt_status(status: EngineRtStatus) -> String {
    let workers = if status.worker_count == 0 {
        "workers none".to_string()
    } else if status.workers_reported != status.worker_count {
        format!(
            "workers pending ({}/{} reported)",
            status.workers_reported, status.worker_count
        )
    } else {
        format!(
            "workers {} priority {}",
            scheduling_policy_name(status.worker_policy),
            if status.worker_priority == ENGINE_SCHED_PRIORITY_MIXED {
                "mixed".to_string()
            } else {
                status.worker_priority.to_string()
            }
        )
    };
    let callback = if status.callback_reported == 0 {
        "callback pending".to_string()
    } else {
        format!(
            "callback {} priority {}",
            scheduling_policy_name(status.callback_policy), status.callback_priority
        )
    };
    format!("{workers}, {callback}")
}

/// Promote the calling thread to realtime scheduling. Linux first requests
/// SCHED_FIFO at the configured priority + 1; permission denial publishes the
/// TID to a non-realtime RealtimeKit helper for asynchronous SCHED_RR
/// promotion. No-op on Apple (CoreAudio already provides an RT callback
/// thread) and when realtime scheduling is disabled.
pub unsafe fn promote_current_thread_rt() {
    engine_promote_current_thread_rt();
}
