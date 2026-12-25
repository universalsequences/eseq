use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::register_audio_natives;
use crate::backend::Color;
use crate::buffer::{BufferTextStyle, CommittedBufferUiSnapshot};
use crate::host::{BufferId, HostCommand};
use crate::hot_reload::{ReloadReport, SourceOverlay};
use crate::layout::{
    LayoutEngine, LayoutNode, TextMeasurer, layout_contains_widget_id,
    relayout_fixed_rect_subtree_paths_in_place, relayout_subtree_paths_result,
    reuse_layout_failure_reason, reuse_layout_node,
    reuse_layout_node_for_subtree_paths_in_place, same_normal_flow_layout_geometry,
    subtree_root_paths,
};
use crate::reactive::ReactiveRegistry;
use crate::vm::{
    EffectTarget, PendingUiUpdate, PendingWidgetTree, ReactiveFieldKey, VM, Value, VmStateSnapshot,
    freeze_widget_tree, probed_shallow_clone, register_core_natives,
};
use crate::widgets::register_widget_natives;

pub type RuntimeError = String;
pub type NativeResult = Result<Value, RuntimeError>;

#[derive(Debug, Clone, Default)]
pub struct RuntimeEvalProfile {
    pub clear_layout_effects: Duration,
    pub vm_parse: Duration,
    pub vm_ast: Duration,
    pub vm_compile: Duration,
    pub vm_execute: Duration,
    pub sync_theme: Duration,
    pub invalidate_symbol_cache: Duration,
    pub flush_widget_trees: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct ReactiveFlushStats {
    pub widget_tree_flushes: usize,
    pub pending_widget_tree_count: usize,
    pub affected_buffers: Vec<String>,
    pub active_buffer_targets: usize,
    pub inactive_buffer_targets: usize,
    pub full_buffer_reruns: usize,
    pub subtree_reruns: usize,
    pub reevaluated_subtree_roots: usize,
    pub pending_subtree_patch_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClearedEffectSource {
    pub source_buffer_id: Option<BufferId>,
    pub runtime_generation: u64,
}

#[derive(Clone)]
pub(crate) struct PendingInlineWidgets {
    pub source_buffer_id: BufferId,
    pub widgets: Vec<Value>,
}

struct ActiveSubtreeReplacement {
    source_buffer_id: Option<BufferId>,
    source_file: Option<PathBuf>,
    target: EffectTarget,
    subtree_root_id: u64,
    tree: Value,
    reactive_dependencies: Vec<ReactiveFieldKey>,
}

#[derive(Debug, Clone, Default)]
pub struct UiInvalidationTrace {
    pub dirty_fields: Vec<String>,
    pub affected_buffers: Vec<String>,
    pub active_buffer_targets: usize,
    pub inactive_buffer_targets: usize,
    pub widget_tree_flushes: usize,
    pub pending_widget_tree_count: usize,
    pub full_buffer_reruns: usize,
    pub subtree_reruns: usize,
    pub reevaluated_subtree_roots: usize,
    pub pending_subtree_patch_count: usize,
    pub subtree_failure_reason: Option<String>,
    pub reactive_apply_duration: Duration,
    pub reactive_flush_duration: Duration,
    pub reactive_cycle_duration: Duration,
    pub reactive_exec_timings: Vec<(String, Duration)>,
    pub reactive_function_profiles: Vec<crate::vm::ReactiveFunctionProfile>,
    pub relayout_mode: Option<String>,
    pub relayout_duration: Duration,
    pub relayout_failure_reason: Option<String>,
}

/// Monotonic UI work counters suitable for event-boundary snapshots.
///
/// Unlike the one-second `ESEQLISP_PROFILE_UI` aggregate, these counters are
/// always available and never reset, so probes can subtract snapshots around
/// one input event without depending on wall-clock logging windows.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UiWorkCounters {
    pub full_buffer_reruns: u64,
    pub subtree_reruns: u64,
    pub reevaluated_subtree_roots: u64,
    pub relayout_reused: u64,
    pub relayout_full: u64,
    pub relayout_subtree: u64,
}

impl UiWorkCounters {
    /// The work done since the `before` snapshot.
    pub fn since(&self, before: &Self) -> Self {
        Self {
            full_buffer_reruns: self.full_buffer_reruns.saturating_sub(before.full_buffer_reruns),
            subtree_reruns: self.subtree_reruns.saturating_sub(before.subtree_reruns),
            reevaluated_subtree_roots: self
                .reevaluated_subtree_roots
                .saturating_sub(before.reevaluated_subtree_roots),
            relayout_reused: self.relayout_reused.saturating_sub(before.relayout_reused),
            relayout_full: self.relayout_full.saturating_sub(before.relayout_full),
            relayout_subtree: self.relayout_subtree.saturating_sub(before.relayout_subtree),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReactiveSetResult {
    pub changed: bool,
    pub effects_dirty: bool,
    pub widgets_dirty: bool,
}

struct RuntimePerfStats {
    enabled: bool,
    window_start: Instant,
    reactive_cycles: u64,
    dirty_updates: u64,
    affected_buffers: u64,
    widget_tree_flushes: u64,
    pending_widget_trees: u64,
    active_buffer_targets: u64,
    inactive_buffer_targets: u64,
    full_buffer_reruns: u64,
    subtree_reruns: u64,
    reevaluated_subtree_roots: u64,
    pending_subtree_patch_count: u64,
    reactive_apply: Duration,
    reactive_flush: Duration,
    reactive_total: Duration,
    relayout_reused: u64,
    relayout_full: u64,
    relayout_subtree: u64,
    relayout_total: Duration,
    relayout_failures: HashMap<String, u64>,
    reactive_exec: HashMap<String, (u64, Duration)>,
}

impl RuntimePerfStats {
    fn new() -> Self {
        Self {
            enabled: std::env::var_os("ESEQLISP_PROFILE_UI").is_some(),
            window_start: Instant::now(),
            reactive_cycles: 0,
            dirty_updates: 0,
            affected_buffers: 0,
            widget_tree_flushes: 0,
            pending_widget_trees: 0,
            active_buffer_targets: 0,
            inactive_buffer_targets: 0,
            full_buffer_reruns: 0,
            subtree_reruns: 0,
            reevaluated_subtree_roots: 0,
            pending_subtree_patch_count: 0,
            reactive_apply: Duration::ZERO,
            reactive_flush: Duration::ZERO,
            reactive_total: Duration::ZERO,
            relayout_reused: 0,
            relayout_full: 0,
            relayout_subtree: 0,
            relayout_total: Duration::ZERO,
            relayout_failures: HashMap::new(),
            reactive_exec: HashMap::new(),
        }
    }

    fn note_reactive_cycle(
        &mut self,
        dirty_updates: usize,
        apply: Duration,
        flush: Duration,
        total: Duration,
        exec_timings: Vec<crate::vm::ReactiveExecTiming>,
        flush_stats: &ReactiveFlushStats,
    ) {
        if !self.enabled {
            return;
        }
        self.reactive_cycles += 1;
        self.dirty_updates += dirty_updates as u64;
        self.affected_buffers += flush_stats.affected_buffers.len() as u64;
        self.widget_tree_flushes += flush_stats.widget_tree_flushes as u64;
        self.pending_widget_trees += flush_stats.pending_widget_tree_count as u64;
        self.active_buffer_targets += flush_stats.active_buffer_targets as u64;
        self.inactive_buffer_targets += flush_stats.inactive_buffer_targets as u64;
        self.full_buffer_reruns += flush_stats.full_buffer_reruns as u64;
        self.subtree_reruns += flush_stats.subtree_reruns as u64;
        self.reevaluated_subtree_roots += flush_stats.reevaluated_subtree_roots as u64;
        self.pending_subtree_patch_count += flush_stats.pending_subtree_patch_count as u64;
        self.reactive_apply += apply;
        self.reactive_flush += flush;
        self.reactive_total += total;
        for timing in exec_timings {
            let key = timing.profile_label();
            let entry = self.reactive_exec.entry(key).or_insert((0, Duration::ZERO));
            entry.0 += 1;
            entry.1 += timing.elapsed;
        }
        self.maybe_emit();
    }

    fn note_relayout(
        &mut self,
        reused: bool,
        subtree_only: bool,
        elapsed: Duration,
        failure_reason: Option<String>,
    ) {
        if !self.enabled {
            return;
        }
        if subtree_only {
            self.relayout_subtree += 1;
        }
        if reused {
            self.relayout_reused += 1;
        } else {
            self.relayout_full += 1;
            if let Some(reason) = failure_reason {
                *self.relayout_failures.entry(reason).or_insert(0) += 1;
            }
        }
        self.relayout_total += elapsed;
        self.maybe_emit();
    }

    fn maybe_emit(&mut self) {
        if !self.enabled || self.window_start.elapsed().as_secs_f64() < 1.0 {
            return;
        }
        let secs = self.window_start.elapsed().as_secs_f64();
        let reactive_avg_ms = if self.reactive_cycles > 0 {
            self.reactive_total.as_secs_f64() * 1000.0 / self.reactive_cycles as f64
        } else {
            0.0
        };
        let apply_avg_ms = if self.reactive_cycles > 0 {
            self.reactive_apply.as_secs_f64() * 1000.0 / self.reactive_cycles as f64
        } else {
            0.0
        };
        let flush_avg_ms = if self.reactive_cycles > 0 {
            self.reactive_flush.as_secs_f64() * 1000.0 / self.reactive_cycles as f64
        } else {
            0.0
        };
        let relayout_calls = self.relayout_reused + self.relayout_full;
        let relayout_avg_ms = if relayout_calls > 0 {
            self.relayout_total.as_secs_f64() * 1000.0 / relayout_calls as f64
        } else {
            0.0
        };
        let affected_buffers_per_cycle = if self.reactive_cycles > 0 {
            self.affected_buffers as f64 / self.reactive_cycles as f64
        } else {
            0.0
        };
        let flushes_per_cycle = if self.reactive_cycles > 0 {
            self.widget_tree_flushes as f64 / self.reactive_cycles as f64
        } else {
            0.0
        };
        eprintln!(
            "[ui-profile][runtime] reactive/s={:.1} dirty/cycle={:.1} buffers/cycle={affected_buffers_per_cycle:.1} flushes/cycle={flushes_per_cycle:.1} apply_avg={apply_avg_ms:.2}ms flush_avg={flush_avg_ms:.2}ms reactive_avg={reactive_avg_ms:.2}ms targets=a{} i{} reruns=full:{} sub:{} roots:{} patches:{} relayout/s={:.1} relayout_avg={relayout_avg_ms:.2}ms reused={} full={} subtree={} fail={} hot={}",
            self.reactive_cycles as f64 / secs,
            if self.reactive_cycles > 0 {
                self.dirty_updates as f64 / self.reactive_cycles as f64
            } else {
                0.0
            },
            self.active_buffer_targets,
            self.inactive_buffer_targets,
            self.full_buffer_reruns,
            self.subtree_reruns,
            self.reevaluated_subtree_roots,
            self.pending_subtree_patch_count,
            relayout_calls as f64 / secs,
            self.relayout_reused,
            self.relayout_full,
            self.relayout_subtree,
            self.top_failure_reason(),
            self.top_reactive_exec(),
        );
        self.window_start = Instant::now();
        self.reactive_cycles = 0;
        self.dirty_updates = 0;
        self.affected_buffers = 0;
        self.widget_tree_flushes = 0;
        self.pending_widget_trees = 0;
        self.active_buffer_targets = 0;
        self.inactive_buffer_targets = 0;
        self.full_buffer_reruns = 0;
        self.subtree_reruns = 0;
        self.reevaluated_subtree_roots = 0;
        self.pending_subtree_patch_count = 0;
        self.reactive_apply = Duration::ZERO;
        self.reactive_flush = Duration::ZERO;
        self.reactive_total = Duration::ZERO;
        self.relayout_reused = 0;
        self.relayout_full = 0;
        self.relayout_subtree = 0;
        self.relayout_total = Duration::ZERO;
        self.relayout_failures.clear();
        self.reactive_exec.clear();
    }

    fn top_failure_reason(&self) -> String {
        self.relayout_failures
            .iter()
            .max_by_key(|(_, count)| *count)
            .map(|(reason, count)| format!("{reason}({count})"))
            .unwrap_or_else(|| "-".to_string())
    }

    fn top_reactive_exec(&self) -> String {
        let mut entries = self
            .reactive_exec
            .iter()
            .map(|(label, (count, total))| (label, *count, *total))
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| b.2.cmp(&a.2));
        let summary = entries
            .into_iter()
            .take(3)
            .map(|(label, count, total)| {
                format!("{label}:{:.1}ms/{count}", total.as_secs_f64() * 1000.0)
            })
            .collect::<Vec<_>>()
            .join(",");
        if summary.is_empty() {
            "-".to_string()
        } else {
            summary
        }
    }
}

fn summarize_cycle_exec_timings(exec_timings: &[crate::vm::ReactiveExecTiming]) -> String {
    let mut entries = exec_timings
        .iter()
        .map(|timing| (timing.profile_label(), timing.elapsed))
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| b.1.cmp(&a.1));
    let summary = entries
        .into_iter()
        .take(5)
        .map(|(label, elapsed)| format!("{label}:{:.2}ms", elapsed.as_secs_f64() * 1000.0))
        .collect::<Vec<_>>()
        .join(", ");
    if summary.is_empty() {
        "-".to_string()
    } else {
        summary
    }
}

fn format_ui_invalidation_trace(
    trace: &UiInvalidationTrace,
    exec_timings: &[crate::vm::ReactiveExecTiming],
) -> String {
    let dirty_fields = if trace.dirty_fields.is_empty() {
        "-".to_string()
    } else {
        trace.dirty_fields.join(",")
    };
    let affected_buffers = if trace.affected_buffers.is_empty() {
        "-".to_string()
    } else {
        trace.affected_buffers.join(",")
    };
    let relayout_mode = trace.relayout_mode.as_deref().unwrap_or("-");
    let relayout_failure = trace.relayout_failure_reason.as_deref().unwrap_or("-");
    let subtree_failure = trace.subtree_failure_reason.as_deref().unwrap_or("-");
    format!(
        "[ui-trace] dirty=[{dirty_fields}] affected=[{affected_buffers}] targets=a{} i{} flushes={} pending={} reruns=full:{} sub:{} roots:{} patches:{} apply_ms={:.3} flush_ms={:.3} total_ms={:.3} subtree-fail={} relayout={} relayout_ms={:.3} fail={} hot=[{}]",
        trace.active_buffer_targets,
        trace.inactive_buffer_targets,
        trace.widget_tree_flushes,
        trace.pending_widget_tree_count,
        trace.full_buffer_reruns,
        trace.subtree_reruns,
        trace.reevaluated_subtree_roots,
        trace.pending_subtree_patch_count,
        trace.reactive_apply_duration.as_secs_f64() * 1000.0,
        trace.reactive_flush_duration.as_secs_f64() * 1000.0,
        trace.reactive_cycle_duration.as_secs_f64() * 1000.0,
        subtree_failure,
        relayout_mode,
        trace.relayout_duration.as_secs_f64() * 1000.0,
        relayout_failure,
        summarize_cycle_exec_timings(exec_timings),
    )
}

fn trace_ui_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ESEQLISP_TRACE_UI").is_some())
}

fn trace_ui_field_enabled(namespace: &str, field: &str) -> bool {
    if !trace_ui_enabled() {
        return false;
    }
    let Some(filter) = std::env::var_os("ESEQLISP_TRACE_UI_FILTER") else {
        return true;
    };
    let filter = filter.to_string_lossy();
    let qualified = format!("{namespace}.{field}");
    filter.split(',').map(str::trim).any(|entry| {
        !entry.is_empty() && (entry == field || entry == qualified || entry == namespace)
    })
}

fn summarize_reactive_item(value: &Value) -> String {
    match value {
        Value::List(items) => format!("<list len={}>", items.len()),
        Value::Map(map) => {
            let mut keys = map.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            let rendered = keys.into_iter().take(8).collect::<Vec<_>>().join(",");
            let suffix = if map.len() > 8 { ",..." } else { "" };
            format!("<map keys=[{rendered}{suffix}] len={}>", map.len())
        }
        Value::String(s) if s.len() > 80 => format!("{:?}...", &s[..80]),
        other => crate::vm::format_lisp_value(other),
    }
}

fn summarize_reactive_value(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "<missing>".to_string();
    };
    match value {
        Value::List(items) => {
            let rendered = items
                .iter()
                .take(12)
                .map(|item| summarize_reactive_item(&item.borrow()))
                .collect::<Vec<_>>()
                .join(" ");
            let suffix = if items.len() > 12 { " ..." } else { "" };
            format!("({rendered}{suffix}) len={}", items.len())
        }
        Value::Map(map) => {
            let mut keys = map.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            let rendered = keys.into_iter().take(12).collect::<Vec<_>>().join(",");
            let suffix = if map.len() > 12 { ",..." } else { "" };
            format!("{{keys=[{rendered}{suffix}]}} len={}", map.len())
        }
        other => crate::vm::format_lisp_value(other),
    }
}

fn expand_sdf_expression(
    expr: &crate::parser::Expression,
    vm: &mut VM,
) -> Result<crate::parser::Expression, String> {
    // Module-owned shader macros must be referenced with qualified names.
    vm.expand_macros_expression(expr)
}

struct SdfCompileResult {
    output: crate::lang::sdf_codegen::SdfShaderOutput,
    expanded_expr: crate::parser::Expression,
    state_symbols: Vec<String>,
}

/// Compile an SDF widget shader in the language of the platform's render
/// backend: MSL for the macOS Metal backend, WGSL for the wgpu backend
/// everywhere else. The registry stores exactly one source per widget, so the
/// emitter choice must match the backend that will consume it.
fn compile_sdf_for_platform_backend(
    expr: &crate::parser::Expression,
    state_symbols: &[String],
    options: crate::lang::sdf_codegen::SdfShaderOptions,
) -> Result<crate::lang::sdf_codegen::SdfShaderOutput, crate::lang::sdf_codegen::CodegenError> {
    compile_sdf_with_arrays_for_platform_backend(expr, state_symbols, &[], options)
}

/// [`compile_sdf_for_platform_backend`] for a shader that reads `arrays`
/// (a `defwidget`'s `(name :floats n)` states).
fn compile_sdf_with_arrays_for_platform_backend(
    expr: &crate::parser::Expression,
    state_symbols: &[String],
    arrays: &[crate::lang::sdf_codegen::MeshArrayState],
    options: crate::lang::sdf_codegen::SdfShaderOptions,
) -> Result<crate::lang::sdf_codegen::SdfShaderOutput, crate::lang::sdf_codegen::CodegenError> {
    #[cfg(target_os = "macos")]
    {
        crate::lang::sdf_codegen::compile_sdf_to_metal_with_arrays(expr, state_symbols, arrays, options)
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::lang::sdf_codegen::compile_sdf_to_wgsl_with_arrays(expr, state_symbols, arrays, options)
    }
}

/// Fill an SDF widget's `shader-state-*` props at construction
/// (`defwidget` constructors and `:material` sliders): bindings for the
/// instance fields its shader reads (kind-bindings spec §7.3), then each
/// scalar state from the prop of that name or the captured `defstate`.
fn fill_sdf_state_props(
    vm: &mut VM,
    widget: &str,
    map: &mut HashMap<String, Rc<RefCell<Value>>>,
) -> Result<(), crate::vm::VMError> {
    let Some(def) = crate::widget_render::sdf_widget::sdf_widget_def(widget) else {
        return Ok(());
    };
    vm.bind_sdf_widget_instance_fields(&def, map)?;
    // Scalars come first in slot order, so their prop names lead.
    for (state_name, prop_name) in def.state.plan.scalars.iter().zip(&def.state.prop_names) {
        let explicit_value = map.get(state_name).map(|cell| cell.borrow().clone());
        if let Some(value) = explicit_value.or_else(|| vm.read_tracked_state_value(state_name)) {
            map.insert(prop_name.clone(), Rc::new(RefCell::new(value)));
        }
    }
    Ok(())
}

/// Compile a macro-expanded shader over its state uniforms for the
/// platform's backend, with the environment's shader options.
fn compile_expanded_sdf(
    expanded: &crate::parser::Expression,
    state_symbols: &[String],
    options: crate::lang::sdf_codegen::SdfShaderOptions,
) -> Result<crate::lang::sdf_codegen::SdfShaderOutput, String> {
    compile_sdf_for_platform_backend(expanded, state_symbols, options).map_err(|e| e.to_string())
}

/// `options` as `defwidget` `widget` compiles with them: a built-in
/// control's face skips the box clip mask.
fn widget_shader_options(
    mut options: crate::lang::sdf_codegen::SdfShaderOptions,
    widget: &str,
) -> crate::lang::sdf_codegen::SdfShaderOptions {
    options.skip_box_clip = crate::widget_render::sdf_widget::is_builtin_face(widget);
    options
}

/// Plan a shader's state (kind-bindings spec §7.3) and hold it to the
/// uniform budget; errors are prefixed with `who`.
fn plan_sdf_state(
    who: &str,
    vm: &VM,
    state_names: &[String],
    expanded: &crate::parser::Expression,
) -> Result<crate::vm::SdfStatePlan, String> {
    let plan = vm.plan_sdf_widget_state(who, state_names, expanded)?;
    match plan.budget_error(who) {
        Some(error) => Err(error),
        None => Ok(plan),
    }
}

/// `sdf->metal`: compile a quoted SDF expression. Singleton fields
/// (`transport.playing`) and captured `defstate`s read as uniforms, as in
/// a `defwidget` with no `:state`.
fn compile_sdf_value(value: &Value, vm: &mut VM) -> Result<SdfCompileResult, String> {
    let expr = crate::lang::sdf_codegen::value_to_expression(value).map_err(|e| e.to_string())?;
    let expanded = expand_sdf_expression(&expr, vm)?;
    let state_symbols = plan_sdf_state("sdf->metal", vm, &[], &expanded)?.uniforms();
    let options = crate::lang::sdf_codegen::SdfShaderOptions::from_env()?;
    let output = compile_expanded_sdf(&expanded, &state_symbols, options)?;
    Ok(SdfCompileResult {
        output,
        expanded_expr: expanded,
        state_symbols,
    })
}

/// Whether the GPU compiler takes a widget's shader. Only Metal is asked;
/// elsewhere a bad shader is reported when the widget is first drawn.
fn check_widget_shader(source: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return crate::ui::metal_backend::check_widget_shader(source);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = source;
        Ok(())
    }
}

/// Compile a `defwidget` shader against its `:state` names (kind-bindings
/// spec §7.3): scalar states and the instance fields the shader reads become
/// uniforms ([`VM::plan_sdf_widget_state`]). Over the uniform budget is an
/// error listing the allocation; so is a bad instance field, and so is a
/// shader that does not compile (`<widget>: shader error: …`, e.g. a call to
/// a material macro whose module is not imported).
///
/// `arrays` are its `(name :floats n)` states (docs/defwidget-array-states-
/// spec.md): the shader reads them as `(name i)` and `(size name)`, and they
/// take two of the uniforms (an instance's place in the shared array buffer).
fn compile_defwidget_shader(
    widget: &str,
    value: &Value,
    vm: &mut VM,
    state_names: &[String],
    arrays: &[crate::lang::sdf_codegen::MeshArrayState],
) -> Result<(SdfCompileResult, crate::vm::SdfStatePlan), String> {
    let shader_error = |e: String| format!("{widget}: shader error: {e}");
    let expr = crate::lang::sdf_codegen::value_to_expression(value)
        .map_err(|e| shader_error(e.to_string()))?;
    let expanded = expand_sdf_expression(&expr, vm).map_err(shader_error)?;
    let plan = plan_sdf_state(widget, vm, state_names, &expanded)?;
    let mut state_symbols = plan.uniforms();
    if !arrays.is_empty() {
        let reserved = crate::lang::sdf_codegen::sdf_array_uniforms();
        if let Some(taken) = state_symbols.iter().find(|name| reserved.contains(name)) {
            return Err(format!("{widget}: {taken} is reserved for array states"));
        }
        let budget = crate::widget_render::sdf_widget::MAX_SDF_STATE_UNIFORMS - reserved.len();
        if state_symbols.len() > budget {
            return Err(format!(
                "{widget}: shader state needs {} floats, over the budget of {budget} \
                 (array states take {} of the {}): {}",
                state_symbols.len(),
                reserved.len(),
                crate::widget_render::sdf_widget::MAX_SDF_STATE_UNIFORMS,
                state_symbols.join(", ")
            ));
        }
        state_symbols.extend(reserved);
    }
    let options = crate::lang::sdf_codegen::SdfShaderOptions::from_env().map_err(shader_error)?;
    let output = compile_sdf_with_arrays_for_platform_backend(
        &expanded,
        &state_symbols,
        arrays,
        widget_shader_options(options, widget),
    )
    .map_err(|e| shader_error(e.to_string()))?;
    Ok((
        SdfCompileResult {
            output,
            expanded_expr: expanded,
            state_symbols,
        },
        plan,
    ))
}

/// One `(name :floats n)` entry of a `defwidget` `:state`: an array state.
fn array_state_entry(entry: &Value) -> Result<crate::lang::sdf_codegen::MeshArrayState, String> {
    let Value::List(items) = entry else {
        return Err("a state entry is a symbol or (name :floats n)".into());
    };
    let items: Vec<Value> = items.iter().map(|item| item.borrow().clone()).collect();
    match items.as_slice() {
        [Value::Symbol(name), Value::Keyword(kind), Value::Number(len)]
            if kind == "floats" && *len >= 1.0 && len.fract() == 0.0 =>
        {
            Ok(crate::lang::sdf_codegen::MeshArrayState { name: name.clone(), len: *len as usize })
        }
        _ => Err(format!(
            "state entry {entry:?}: an array state is (name :floats n), n a positive integer"
        )),
    }
}

/// Compile a mesh widget's stages for the platform's render backend, as
/// [`compile_sdf_for_platform_backend`] does a 2-D shader.
fn compile_mesh_for_platform_backend(
    vertex: &crate::parser::Expression,
    fragment: &crate::parser::Expression,
    state_symbols: &[String],
    arrays: &[crate::lang::sdf_codegen::MeshArrayState],
) -> Result<crate::lang::sdf_codegen::MeshShaderOutput, crate::lang::sdf_codegen::CodegenError> {
    #[cfg(target_os = "macos")]
    {
        crate::lang::sdf_codegen::compile_mesh_to_metal(vertex, fragment, state_symbols, arrays)
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::lang::sdf_codegen::compile_mesh_to_wgsl(vertex, fragment, state_symbols, arrays)
    }
}

/// Compile a mesh `defwidget` (one with `:vertex`; docs/defwidget-vertex-
/// stage.md): both bodies macro-expanded, their state planned together (the
/// scalars and instance fields either stage reads are its uniforms), then
/// lowered. Also the widget's stub 2-D shader, which paints nothing.
fn compile_defwidget_mesh(
    widget: &str,
    vertex: &Value,
    fragment: &Value,
    vm: &mut VM,
    state_names: &[String],
    arrays: Vec<crate::lang::sdf_codegen::MeshArrayState>,
    animates: bool,
) -> Result<(crate::widget_render::mesh_widget::MeshWidgetDef, crate::vm::SdfStatePlan, SdfCompileResult), String> {
    use crate::parser::Expression;
    let shader_error = |e: String| format!("{widget}: shader error: {e}");
    let mut expand = |value: &Value| -> Result<Expression, String> {
        let expr = crate::lang::sdf_codegen::value_to_expression(value)
            .map_err(|e| shader_error(e.to_string()))?;
        expand_sdf_expression(&expr, vm).map_err(shader_error)
    };
    let vertex_expr = expand(vertex)?;
    let fragment_expr = expand(fragment)?;
    let both = Expression::List(vec![
        Expression::Symbol("do".into()),
        vertex_expr.clone(),
        fragment_expr.clone(),
    ]);
    let plan = plan_sdf_state(widget, vm, state_names, &both)?;
    let state_uniforms = plan.uniforms();
    let output = compile_mesh_for_platform_backend(&vertex_expr, &fragment_expr, &state_uniforms, &arrays)
        .map_err(|e| shader_error(e.to_string()))?;
    let stub = Expression::List(
        std::iter::once(Expression::Symbol("rgba".into()))
            .chain([0.0; 4].map(Expression::Number))
            .collect(),
    );
    let options = crate::lang::sdf_codegen::SdfShaderOptions::from_env().map_err(shader_error)?;
    let stub_output = compile_expanded_sdf(&stub, &[], options).map_err(shader_error)?;
    Ok((
        crate::widget_render::mesh_widget::MeshWidgetDef {
            name: widget.to_string(),
            shader_source: output.shader_source,
            vertex_expr,
            fragment_expr,
            state_uniforms: state_uniforms.clone(),
            arrays,
            animates,
        },
        plan,
        SdfCompileResult { output: stub_output, expanded_expr: stub, state_symbols: state_uniforms },
    ))
}

/// `path` as given when absolute, else the first that exists of: beside the
/// executing chunk's source file, beside the file being loaded, the working
/// directory, a content root (`instruments/…`); else as given. A view's call through a wrapper function
/// runs in the wrapper's file, so a top-level `mesh-load` (resolved while its
/// file loads) is the reliable way to name a file beside a ui.lisp.
fn source_relative_path(vm: &VM, path: &str) -> std::path::PathBuf {
    let path = std::path::PathBuf::from(path);
    if path.is_absolute() {
        return path;
    }
    [vm.current_source_file(), vm.source_manager.current_source_file()]
        .into_iter()
        .flatten()
        .filter_map(|file| file.parent().map(|dir| dir.join(&path)))
        .find(|candidate| candidate.exists())
        .unwrap_or_else(|| crate::hot_reload::resolve_content_relative_asset(&path.to_string_lossy()))
}

/// The constructor native of `defwidget` `name`: builds the widget map and
/// fills its state props. A mesh widget's relative `:src` is resolved here,
/// against the file whose view is constructing it.
fn register_defwidget_constructor(vm: &mut VM, name: &str) {
    let widget_type = name.to_string();
    vm.register_ref_aware_native_with_vm(name, move |args, vm| {
        if let Some(message) = crate::widgets::undeclared_sdf_binding_error(&widget_type, &args) {
            // Logged too: a view re-run's error is otherwise
            // only traced (ESEQLISP_TRACE_UI).
            crate::vm::log_native_misuse(&widget_type, &message);
            vm.fail_native_call(crate::vm::VMError::Instance(message));
            return Value::Nil;
        }
        let mut widget = crate::widgets::build_widget(&widget_type, args);
        vm.qualify_widget_stable_key(&mut widget);
        let mut widget = vm.restyle_part(widget);
        if let Value::Map(map) = &mut widget {
            if let Err(error) = fill_sdf_state_props(vm, &widget_type, map) {
                vm.fail_native_call(error);
                return Value::Nil;
            }
            if crate::widget_render::mesh_widget::mesh_widget_def(&widget_type).is_some()
                && let Some(src) = map.get("src")
            {
                let resolved = match &*src.borrow() {
                    Value::String(path) => Some(source_relative_path(vm, path)),
                    _ => None,
                };
                if let Some(resolved) = resolved {
                    *src.borrow_mut() = Value::String(resolved.display().to_string());
                }
            }
        }
        widget
    });
}

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

thread_local! {
    static MATERIAL_SHADER_CACHE: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
    /// A material's source, widget props and the definitions and kinds it
    /// expands against -> its shader name: a re-render skips the expansion
    /// and state plan [`MATERIAL_SHADER_CACHE`] is keyed after.
    static MATERIAL_SOURCE_CACHE: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
    /// Theme generation the SDF widget registry was last recompiled against.
    static SDF_THEME_RECOMPILE_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Iterative walk — SDF expressions can nest deeply enough that recursion is a
/// stack risk (see Expression::clone).
fn expression_contains_keyword(expr: &crate::parser::Expression) -> bool {
    use crate::parser::Expression;
    let mut stack = vec![expr];
    while let Some(e) = stack.pop() {
        match e {
            Expression::Keyword(_) => return true,
            Expression::List(items) | Expression::QuoteList(items) => stack.extend(items.iter()),
            Expression::Quasiquote(inner)
            | Expression::Unquote(inner)
            | Expression::UnquoteSplicing(inner) => stack.push(inner),
            Expression::Symbol(_)
            | Expression::String(_)
            | Expression::QuoteSymbol(_)
            | Expression::Number(_) => {}
        }
    }
    false
}

/// Theme keyword colors are baked into SDF shader source as literals at emit
/// time, so a theme switch has to re-emit those shaders. Re-registering a def
/// under the same name changes its stored source and bumps the registry
/// generation, which makes both render backends rebuild exactly the changed
/// pipelines on the next frame. Returns true if any shader source changed.
pub fn recompile_theme_dependent_sdf_shaders() -> bool {
    let generation = crate::ui::theme::generation();
    if SDF_THEME_RECOMPILE_GENERATION.with(|g| g.get()) == generation {
        return false;
    }
    SDF_THEME_RECOMPILE_GENERATION.with(|g| g.set(generation));
    let options = match crate::lang::sdf_codegen::SdfShaderOptions::from_env() {
        Ok(options) => options,
        Err(_) => return false,
    };
    let mut changed = false;
    for def in crate::widget_render::sdf_widget::sdf_widget_defs() {
        if !expression_contains_keyword(&def.sdf_expr) {
            continue;
        }
        let options = widget_shader_options(options, &def.name);
        match compile_sdf_with_arrays_for_platform_backend(&def.sdf_expr, &def.state_uniforms, &def.arrays, options) {
            Ok(output) => {
                if output.shader_source != def.shader_source {
                    let mut new_def = (*def).clone();
                    new_def.shader_source = output.shader_source;
                    new_def.region_count = output.region_count;
                    crate::widget_render::sdf_widget::register_sdf_widget(new_def);
                    changed = true;
                }
            }
            Err(e) => {
                eprintln!("theme recompile of SDF widget '{}' failed: {}", def.name, e);
            }
        }
    }
    for def in crate::widget_render::mesh_widget::mesh_widget_defs() {
        if !expression_contains_keyword(&def.fragment_expr) && !expression_contains_keyword(&def.vertex_expr) {
            continue;
        }
        match compile_mesh_for_platform_backend(&def.vertex_expr, &def.fragment_expr, &def.state_uniforms, &def.arrays) {
            Ok(output) if output.shader_source != def.shader_source => {
                let mut new_def = (*def).clone();
                new_def.shader_source = output.shader_source;
                crate::widget_render::mesh_widget::register_mesh_widget(new_def);
                changed = true;
            }
            Ok(_) => {}
            Err(e) => eprintln!("theme recompile of mesh widget '{}' failed: {}", def.name, e),
        }
    }
    changed
}

/// Extract origin_t from a widget's min/max/origin props.
fn compute_origin_t(map: &HashMap<String, Rc<RefCell<Value>>>) -> f64 {
    let num_prop = |key: &str| -> Option<f64> {
        map.get(key).and_then(|v| match &*v.borrow() {
            Value::Number(n) => Some(*n),
            _ => None,
        })
    };
    let min = num_prop("min").unwrap_or(0.0);
    let max = num_prop("max").unwrap_or(1.0);
    let origin = num_prop("origin").unwrap_or(min);
    let range = max - min;
    if range > 0.0 {
        ((origin - min) / range).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn expr_to_source(expr: &crate::parser::Expression) -> String {
    use crate::parser::Expression;

    match expr {
        Expression::Symbol(s) => s.clone(),
        Expression::Keyword(s) => format!(":{s}"),
        Expression::String(s) => format!("{s:?}"),
        Expression::QuoteSymbol(s) => format!("'{s}"),
        Expression::QuoteList(items) => {
            let inner = items
                .iter()
                .map(expr_to_source)
                .collect::<Vec<_>>()
                .join(" ");
            format!("'({inner})")
        }
        Expression::Number(n) => {
            if n.fract() == 0.0 {
                format!("{n:.1}")
            } else {
                n.to_string()
            }
        }
        Expression::List(items) => {
            let inner = items
                .iter()
                .map(expr_to_source)
                .collect::<Vec<_>>()
                .join(" ");
            format!("({inner})")
        }
        Expression::Quasiquote(inner) => format!("`{}", expr_to_source(inner)),
        Expression::Unquote(inner) => format!(",{}", expr_to_source(inner)),
        Expression::UnquoteSplicing(inner) => format!(",@{}", expr_to_source(inner)),
    }
}

fn parse_one_expr(src: &str) -> Result<crate::parser::Expression, String> {
    let tokens = crate::parser::Parser::new(src.to_string())
        .parse()
        .map_err(|e| format!("{e:?}"))?;
    let mut ast = crate::parser::ASTParser::new(tokens);
    ast.parse()
        .map_err(|e| format!("{e:?}"))?
        .into_iter()
        .next()
        .ok_or_else(|| "expected one expression".to_string())
}

/// Build an exact SDF expression for a built-in slider material so `d` and
/// lighting operate on the same geometry as the native widget shader.
fn build_material_shader_expr(
    widget_type: &str,
    material_expr: &crate::parser::Expression,
) -> Result<crate::parser::Expression, String> {
    let material_src = expr_to_source(material_expr);
    let src = match widget_type {
        "slider" | "hslider" => format!(
            r#"
            (sdf/layer
              (if (> value_t 0.005)
                (sdf/fill
                  (let ((__half_w (* 0.5 aspect value_t))
                        (__half_h 0.32)
                        (__radius (min 0.18 (min __half_h (max __half_w 0.001)))))
                    (let ((x (+ (* 0.5 x) (* 0.5 aspect (- 1.0 value_t))))
                          (y (* 0.5 y)))
                      (sdf/rounded-rect __half_w __half_h __radius)))
                  {material_src})
                (sdf/paint (sdf/rect 0.0 0.0) (rgba 0.0 0.0 0.0 0.0))))
            "#
        ),
        "vslider" => format!(
            r#"
            (sdf/layer
              (let ((__fill_lo (min value_t origin_t))
                    (__fill_hi (max value_t origin_t))
                    (__fill_span (- __fill_hi __fill_lo)))
                (if (> __fill_span 0.005)
                  (sdf/fill
                    (let ((__half_w (* 0.32 aspect))
                          (__half_h (* 0.5 __fill_span))
                          (__radius (min 0.063 (min __half_w (max (* 0.5 __fill_span) 0.001)))))
                      (let ((x (* 0.5 aspect x))
                            (y (* 0.5 (+ (* aspect y) (- (+ __fill_lo __fill_hi) 1.0)))))
                        (sdf/rounded-rect __half_w __half_h __radius)))
                    {material_src})
                  (sdf/paint (sdf/rect 0.0 0.0) (rgba 0.0 0.0 0.0 0.0)))))
            "#
        ),
        _ => {
            return Err(format!(
                "widget type '{widget_type}' does not support :material"
            ));
        }
    };
    parse_one_expr(&src)
}

/// Compile a :material value for a built-in widget, caching the result.
/// Returns the registered SDF widget name if successful.
fn compile_widget_material(
    widget_type: &str,
    material_val: &Value,
    vm: &mut VM,
    prop_binding_keys: &[String],
) -> Result<String, String> {
    let material_expr =
        crate::lang::sdf_codegen::value_to_expression(material_val).map_err(|e| e.to_string())?;

    // The material's state names: the widget's props (plus origin_t for a
    // vslider, so it gets a uniform slot); captured defstates read too.
    let mut state_names: Vec<String> = prop_binding_keys.to_vec();
    if widget_type == "vslider" {
        state_names.push("origin_t".to_string());
    }
    state_names.sort();
    state_names.dedup();
    let options = crate::lang::sdf_codegen::SdfShaderOptions::from_env()?;

    // Everything the expansion and the plan read: the same source against
    // the same definitions and kinds compiles to the same shader.
    let mut hasher = DefaultHasher::new();
    widget_type.hash(&mut hasher);
    expr_to_source(&material_expr).hash(&mut hasher);
    state_names.hash(&mut hasher);
    vm.definition_generation().hash(&mut hasher);
    vm.instance_kind_schema_generation().hash(&mut hasher);
    options.hash(&mut hasher);
    let source_key = hasher.finish();
    if let Some(name) = MATERIAL_SOURCE_CACHE.with(|c| c.borrow().get(&source_key).cloned()) {
        return Ok(name);
    }
    let name = compile_material_shader(widget_type, &material_expr, vm, state_names, options)?;
    MATERIAL_SOURCE_CACHE.with(|c| c.borrow_mut().insert(source_key, name.clone()));
    Ok(name)
}

/// [`compile_widget_material`] past its source cache: expand and plan the
/// material, then compile it unless an identical expansion already was.
fn compile_material_shader(
    widget_type: &str,
    material_expr: &crate::parser::Expression,
    vm: &mut VM,
    state_names: Vec<String>,
    options: crate::lang::sdf_codegen::SdfShaderOptions,
) -> Result<String, String> {
    let shader_expr = build_material_shader_expr(widget_type, material_expr)?;
    let expanded = expand_sdf_expression(&shader_expr, vm)?;
    let plan = plan_sdf_state("material", vm, &state_names, &expanded)?;
    let state_symbols = plan.uniforms();
    let mut hasher = DefaultHasher::new();
    widget_type.hash(&mut hasher);
    expr_to_source(&expanded).hash(&mut hasher);
    state_names.hash(&mut hasher);
    // The plan: a kind reload that changes the fields read recompiles.
    state_symbols.hash(&mut hasher);
    for field in &plan.fields {
        (&field.kind, &field.field, field.rgb).hash(&mut hasher);
    }
    options.hash(&mut hasher);
    let cache_key = hasher.finish();

    if let Some(name) = MATERIAL_SHADER_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        return Ok(name);
    }

    let output = compile_sdf_for_platform_backend(&expanded, &state_symbols, options)
        .map_err(|e| e.to_string())?;

    let paint_margin =
        crate::widget_render::sdf_widget::estimate_shadow_paint_margin(&expanded, 16.0, 8.0);

    let shader_name = format!("{}__mat_{:x}", widget_type, cache_key);
    crate::widget_render::sdf_widget::register_inline_shader(
        shader_name.clone(),
        output.shader_source,
        expanded,
        state_symbols,
        crate::widget_render::sdf_widget::SdfWidgetState {
            names: state_names,
            plan,
            kind_generation: std::cell::Cell::new(vm.instance_kind_schema_generation()),
            prop_names: Vec::new(),
        },
        paint_margin,
    );

    MATERIAL_SHADER_CACHE.with(|c| c.borrow_mut().insert(cache_key, shader_name.clone()));

    Ok(shader_name)
}

#[derive(Debug, Clone)]
pub enum TileOp {
    SplitRight(Option<String>),
    SplitBelow(Option<String>),
    DeleteWindow,
    DeleteOtherWindows,
    OtherWindow,
    SetWindowBuffer(String),
    /// Switch the buffer in the tile currently showing `current` to `new_name`.
    SetWindowBufferFor {
        current: String,
        new_name: String,
    },
    /// Focus the tile currently showing buffer `name` (no-op when none does).
    SelectWindowFor(String),
    /// Show buffer `name` in the right-side pane inspect mode opens source
    /// in, splitting the root to create it when it is not open.
    ShowInSidePane(String),
    /// Close the tile currently showing buffer `name` (no-op when none does,
    /// or when it is the only tile).
    CloseWindowFor(String),
    SetWindowTabsFor {
        current: String,
        tabs: Vec<LayoutTabSpec>,
    },
    ClearWindowTabsFor {
        current: String,
    },
    SetLayout(LayoutSpec),
    /// Show a named view (a whole layout), building it from `spec` the
    /// first time (`select-view`).
    SelectView { name: String, spec: Option<LayoutSpec> },
    /// Forget a stashed view (`delete-view`).
    DeleteView(String),
    /// Mount a UI buffer in the window titlebar band, or clear it (`None`).
    SetTitlebar(Option<TitlebarSpec>),
    /// Mount a UI buffer in the window bottom bar band, or clear it (`None`).
    SetBottomBar(Option<BottomBarSpec>),
    /// Mount a transparent window-level overlay buffer (for global modals), or
    /// clear it (`None`).
    SetOverlayBuffer(Option<String>),
    /// Declare (or clear, with `footer: None`) the footer of a buffer.
    /// `top` declares the header (`set-buffer-header`) instead.
    SetBufferFooter { buffer: String, footer: Option<FooterSpec>, top: bool },
    /// Programmatically scroll the tile showing `buffer` (clamped natively).
    SetTileScroll { buffer: String, left: Option<f32>, top: Option<f32> },
    /// Scroll every mounted `scroll` widget in `group` inside `buffer` by the
    /// minimum distance needed to maximize the number of matching keyed
    /// descendants fully visible in their own scroll viewports.
    ScrollGroupRevealKeys { buffer: String, group: String, keys: Vec<String> },
}

/// `set-buffer-footer`: the buffer docked at the bottom of every tile that
/// shows the declaring buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct FooterSpec {
    pub buffer: String,
    /// Band height in cells; with `auto_rows`, the smallest it gets.
    pub rows: f32,
    /// Fit the band to the footer's content height, between `rows` and
    /// `max_rows`.
    pub auto_rows: bool,
    pub max_rows: f32,
    /// Theme color name painted behind the footer.
    pub background_color_name: Option<String>,
}

/// `set-titlebar`: the buffer shown in the titlebar band and how it sits there.
#[derive(Debug, Clone, PartialEq)]
pub struct TitlebarSpec {
    pub buffer: String,
    /// Band height in cells; the native titlebar band is the floor.
    pub height: f32,
    /// Theme color name painted behind the buffer.
    pub background_color_name: Option<String>,
    /// The band only spans the tiles under the native window buttons; the
    /// other tiles run to the window's top edge.
    pub corner: bool,
}

/// `set-bottom-bar`: the buffer pinned across the bottom edge of the window,
/// outside the user's split tree.
#[derive(Debug, Clone, PartialEq)]
pub struct BottomBarSpec {
    pub buffer: String,
    /// Band height in cells.
    pub height: f32,
    /// Theme color name painted behind the buffer.
    pub background_color_name: Option<String>,
    /// When true, full-height `:flush true` edge sidebars extend all the way
    /// to the window's bottom edge, and the bottom bar spans between them.
    pub avoid_flush: bool,
}

/// Declarative layout specification for `set-layout`.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutTabSpec {
    pub label: String,
    pub buffer_name: String,
    pub on_close: Option<Value>,
    /// `:on-select (lambda (buffer tab-index) ...)`: fired when a click on
    /// the tab strip switches the tile to this tab's buffer.
    pub on_select: Option<Value>,
    /// `:icon "widget-name"`: a `defwidget` drawn in a chip left of the
    /// label. Its shader may read `selected` (1 on the shown tab).
    pub icon: Option<String>,
    /// `:icon-fill color`: the chip's fill behind the icon. Without it an
    /// icon gets a colour derived from its widget name.
    pub icon_fill: Option<crate::backend::Color>,
}

#[derive(Debug, Clone)]
pub enum LayoutSpec {
    Buffer {
        name: String,
        tabs: Vec<LayoutTabSpec>,
        hide_status: bool,
        borderless: bool,
        flush: bool,
        border_width_px: f32,
        border_radius_px: f32,
        background_color: Option<Color>,
        background_color_name: Option<String>,
        min_width: Option<f32>,
        min_height: Option<f32>,
        max_width: Option<f32>,
        max_height: Option<f32>,
        /// The most rows it takes until its split is resized.
        start_height: Option<f32>,
        collapse_threshold: Option<f32>,
        on_collapse: Option<Value>,
        expand_edge: Option<crate::tile::TileDropEdge>,
        expand_threshold: Option<f32>,
        on_expand: Option<Value>,
    },
    Rows {
        gap: f32,
        /// The margin to the window edge when this split is the root
        /// (`:outer-gap`); `None` uses `gap`.
        outer_gap: Option<f32>,
        remember: Option<String>,
        panes: Vec<(f32, LayoutSpec)>,
    },
    Cols {
        gap: f32,
        outer_gap: Option<f32>,
        remember: Option<String>,
        panes: Vec<(f32, LayoutSpec)>,
    },
}

/// A palette section (docs/command-palette-spec.md §5): commands whose
/// `:group` names it list under a header with this icon.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandGroup {
    pub name: String,
    pub icon: Option<String>,
}

/// One entry of a command's `:choices` (docs/command-palette-spec.md §3.2).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandChoice {
    pub label: String,
    /// What the command is called with.
    pub value: Value,
    pub detail: Option<String>,
    /// False for a choice with `:search false`: kept out of the palette's
    /// search across `:searchable` commands (a per-instrument "Default").
    pub searchable: bool,
    /// True for a choice with `:search :parent`: search lists it as the
    /// pick before it (an instrument's "Default" preset is the instrument),
    /// ranked above that pick's deeper choices.
    pub stands_for_parent: bool,
    /// A `sound-glyph` source key (`:glyph`): the row draws that glyph.
    pub glyph: Option<String>,
    /// A `button-icon` glyph name (`:icon`): drawn before the label.
    pub icon: Option<String>,
    /// Whether this choice shows a checkmark (`:checked true`), independent of
    /// a single-valued `:current` match (e.g. multi-membership packs).
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolMetadata {
    pub signature: String,
    pub docs: String,
    /// Accepted keyword argument names, normalized to include the leading `:`.
    /// Explicit metadata avoids confusing keyword-valued examples for names.
    pub keyword_args: Vec<String>,
}

fn normalize_keyword_args<I, S>(keyword_args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    keyword_args
        .into_iter()
        .map(|keyword| format!(":{}", keyword.as_ref().trim_start_matches(':')))
        .filter(|keyword| keyword.len() > 1 && seen.insert(keyword.clone()))
        .collect()
}

#[derive(Clone)]
pub(crate) struct PendingModeDefinition {
    pub name: String,
    pub read_only: bool,
    pub live_keys: bool,
    pub on_enter: Option<String>,
    pub on_key: Option<String>,
    /// Parent mode whose keymap, on-key handler and live-keys opt-in this
    /// mode inherits (`define-mode … :inherit "parent"`).
    pub inherit: Option<String>,
    /// Handler that saves a buffer in this mode instead of writing a file
    /// (`define-mode … :on-save "fn"`).
    pub on_save: Option<String>,
    /// Function of a buffer's name saying what it shows, for the agent
    /// (`define-mode … :describe "fn"`).
    pub describe: Option<String>,
}

/// Buffer metadata mirrored into the runtime for `buffer-info-list`.
#[derive(Clone, Default)]
pub struct SharedBufferInfo {
    pub name: String,
    pub mode: String,
    pub path: Option<String>,
    pub line_count: usize,
    pub dirty: bool,
    pub read_only: bool,
}

/// `(palette-prompt title ...)`: the command palette as a one-line text
/// prompt. Enter with text calls `on_submit` with it; with the field empty
/// it runs the highlighted action instead. With `choices`, the highlighted
/// row decides: a choice calls `on_submit` with the text (which may be
/// empty) and the choice's value, an action runs.
#[derive(Clone, Debug)]
pub struct PalettePrompt {
    pub title: String,
    /// Shown in the empty field (the current name, for a rename).
    pub placeholder: String,
    pub on_submit: Value,
    /// Rows under the field: each has a label, zero-argument callable, and
    /// optional row metadata (`detail`, `icon`, `checked`).
    pub actions: Vec<PaletteAction>,
    /// Rows above the actions, one of which goes with the text.
    pub choices: Vec<PaletteChoice>,
    /// A first row with this label that submits the field (`Save  ⏎`): the
    /// prompt's button. Enter on it calls `on_submit` with the text, empty
    /// or not.
    pub submit_label: Option<String>,
}

/// A `palette-prompt` action row.
#[derive(Clone, Debug)]
pub struct PaletteAction {
    pub label: String,
    pub on_select: Value,
    pub detail: Option<String>,
    pub icon: Option<String>,
    pub checked: bool,
}

/// A `palette-prompt` choice row.
#[derive(Clone, Debug)]
pub struct PaletteChoice {
    pub label: String,
    /// What `on_submit` gets as its second argument.
    pub value: Value,
    /// A color chip before the label.
    pub swatch: Option<crate::backend::Color>,
}

/// Per-frame `:on-tick` bookkeeping (spores-spec §5.5): which instances
/// sleep, when the last tick ran, and a cache of whether any registered kind
/// declares `:on-tick` at all, keyed by the schema generation, so a project
/// without tick kinds pays one integer compare per frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct InstanceTickState {
    asleep: HashSet<crate::vm::InstanceId>,
    last: Option<Instant>,
    tick_kinds: Option<(u64, bool)>,
    active: bool,
}

#[derive(Clone, Default)]
pub(crate) struct RuntimeBridgeState {
    pub(crate) instance_ticks: InstanceTickState,
    /// The module of the chunk executing the current native call (None =
    /// implicit eseq.vanilla). Stamped by `register_native_impl` before
    /// each dispatch so registration natives (`bind-key`, `define-mode`,
    /// …) can qualify late-bound handler-name strings (spec §5).
    pub current_native_module: Option<String>,
    pub current_buffer_id: Option<BufferId>,
    pub current_buffer_name: String,
    pub current_buffer_path: Option<PathBuf>,
    pub current_buffer_text: String,
    pub current_sexp: Option<String>,
    pub status_message: Option<String>,
    pub queued_commands: Vec<HostCommand>,
    pub lisp_bindings: HashMap<String, String>,
    pub pending_eval_buffer: Option<BufferId>,
    /// (buffer name, stable-key substring) a native asked the editor to
    /// scroll into view once that buffer's tile has a layout.
    pub pending_widget_reveal: Option<(String, String)>,
    pub pending_save: bool,
    /// `(command-group name :icon icon)` registrations, in first-registered
    /// order: the palette's section order and header icons.
    pub command_groups: Vec<CommandGroup>,
    /// `(command-palette [command])` asked the editor to open the palette,
    /// on that command's choice stage when one is named.
    pub pending_open_command_palette: Option<Option<String>>,
    pub pending_palette_prompt: Option<PalettePrompt>,
    pub pending_save_as: Option<PathBuf>,
    pub pending_load: bool,
    pub current_buffer_read_only: bool,
    pub pending_set_read_only: Option<bool>,
    pub current_buffer_mode: String,
    /// Whether the active buffer's mode saves it through an `:on-save`
    /// handler rather than to a file.
    pub current_buffer_saves_itself: bool,
    pub pending_mode_defs: Vec<PendingModeDefinition>,
    pub pending_mode_bindings: Vec<(String, String, String)>, // (mode, key, handler)
    /// `(mode-add-completions mode items)`: extra completion candidates a
    /// mode offers its buffers (mode, items).
    pub pending_mode_completions: Vec<(String, Vec<crate::mode::CompletionItem>)>,
    pub pending_set_mode: Option<String>,
    pub pending_set_mode_for: Vec<(String, String)>, // (buffer_name, mode_name)
    pub pending_open_file: Option<String>,
    pub pending_widget_tree: Option<Value>,
    pub pending_buffer_widget_trees: Vec<PendingUiUpdate>,
    pub pending_inline_widgets: Option<PendingInlineWidgets>,
    pub pending_create_buffer: Option<String>,
    pub pending_cleared_effect_sources: Vec<ClearedEffectSource>,
    pub pending_switch_buffer: Option<String>,
    pub pending_set_text: Option<String>,
    pub pending_set_text_for: Vec<(String, String)>,
    pub pending_append_text_for: Vec<(String, String, String)>,
    pub pending_append_lines_for: Vec<(String, Vec<String>)>,
    pub pending_remove_lines_for: Vec<(String, Vec<String>)>,
    pub pending_set_lines: Option<Vec<String>>,
    pub pending_set_buffer_styles: Option<Vec<BufferTextStyle>>,
    pub pending_goto_line: Option<usize>,
    pub current_line_number: usize,
    pub current_line_text: String,
    pub buffer_names: Vec<String>,
    /// Per-buffer metadata mirrored for the buffer-list UI, same order as
    /// `buffer_names` (most to least recently selected).
    pub buffer_infos: Vec<SharedBufferInfo>,
    /// Names of buffers currently presented in a tile, sorted by name.
    pub visible_buffer_names: Vec<String>,
    /// Each view's content tiles' buffers, in tree order: the one showing
    /// and every stashed one (`view-buffers`).
    pub view_buffer_names: HashMap<String, Vec<String>>,
    /// Each view's live split tree as a layout body (`view-arrangement`):
    /// a buffer name, or `(:cols ratio a ratio b)` / `(:rows …)`.
    pub view_arrangements: HashMap<String, Value>,
    /// A tile is being dragged (`:drag-type "tile"`): `tile-dragging?`.
    pub tile_dragging: bool,
    /// Nearest `:hover-info` string under the pointer across all tiles: `hover-info`.
    pub hover_info: Option<String>,
    pub pending_cycle_view_mode: bool,
    pub pending_toggle_line_numbers: bool,
    pub pending_toggle_global_line_numbers: bool,
    pub pending_set_view_mode: Option<String>,
    pub current_view_mode: String,
    pub pending_set_text_zoom: Option<f64>,
    pub pending_set_ui_zoom: Option<f64>,
    /// (message, kind, progress); progress only applies to loading toasts.
    pub pending_toasts: Vec<(String, crate::host::ToastKind, Option<f32>)>,
    pub current_text_zoom: f64,
    pub current_ui_zoom: f64,
    // Tiling operations — processed in order enqueued
    pub pending_tile_ops: Vec<TileOp>,
    pub pending_window_hide_status: bool,
    pub pending_resize_window: Option<f64>,
    /// Theme map to apply (from `apply-theme` native).
    pub pending_apply_theme: Option<Value>,
    /// Callback for a requested theme pick (`theme-pick-start`).
    pub pending_theme_pick: Option<Value>,
    /// Scratch buffers to create with initial text (name, text).
    pub pending_scratch_buffers: Vec<(String, String)>,
}

pub(crate) type SharedBridgeState = Rc<RefCell<RuntimeBridgeState>>;

pub struct NativeContext {
    shared: SharedBridgeState,
    reactive_reads: Vec<ReactiveFieldKey>,
    reactive_invalidations: Vec<(ReactiveFieldKey, Value)>,
    reactive_sets: Vec<(String, String, Value)>,
    instance_kinds: Vec<crate::vm::InstanceKindSchema>,
}

impl NativeContext {
    pub(crate) fn new(shared: SharedBridgeState) -> Self {
        Self {
            shared,
            reactive_reads: Vec::new(),
            reactive_invalidations: Vec::new(),
            reactive_sets: Vec::new(),
            instance_kinds: Vec::new(),
        }
    }

    /// Wake an instance's `:on-tick` (it ticks again from the next frame).
    pub fn wake_instance_tick(&mut self, id: crate::vm::InstanceId) {
        let mut shared = self.shared.borrow_mut();
        shared.instance_ticks.asleep.remove(&id);
        shared.instance_ticks.active = true;
    }

    /// Register (or re-register) an instance kind's `:state` schema and
    /// `:view` in the calling VM once the native returns successfully
    /// (`def-kind`, instance-kinds spec §3). A schema the VM rejects turns
    /// the call into an error status.
    pub fn register_instance_kind(&mut self, schema: crate::vm::InstanceKindSchema) {
        self.instance_kinds.push(schema);
    }

    /// Inject a reactive dependency for the currently rendering effect.
    /// Calls made outside reactive rendering are intentionally inert.
    pub fn track_reactive_read(&mut self, namespace: impl Into<String>, field: impl Into<String>) {
        self.reactive_reads.push(ReactiveFieldKey::new(namespace, field));
    }

    /// The host-side equivalent of `(set! NS.field value)`,
    /// applied after the native returns. Only writable namespaces accept it.
    pub fn reactive_set(
        &mut self,
        namespace: impl Into<String>,
        field: impl Into<String>,
        value: Value,
    ) {
        self.reactive_sets
            .push((namespace.into(), field.into(), value));
    }

    /// Dirty effects which previously tracked this host-owned reactive source.
    /// `generation` must change for each semantic invalidation.
    pub fn invalidate_reactive_source(
        &mut self,
        namespace: impl Into<String>,
        field: impl Into<String>,
        generation: Value,
    ) {
        self.reactive_invalidations
            .push((ReactiveFieldKey::new(namespace, field), generation));
    }

    pub fn current_buffer_id(&self) -> Option<BufferId> {
        self.shared.borrow().current_buffer_id
    }

    pub fn current_buffer_name(&self) -> String {
        self.shared.borrow().current_buffer_name.clone()
    }

    pub fn current_buffer_text(&self) -> String {
        self.shared.borrow().current_buffer_text.clone()
    }

    pub fn current_buffer_path(&self) -> Option<PathBuf> {
        self.shared.borrow().current_buffer_path.clone()
    }

    pub fn current_sexp(&self) -> Option<String> {
        self.shared.borrow().current_sexp.clone()
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.shared.borrow_mut().status_message = Some(status.into());
    }

    pub fn enqueue_command(&mut self, command: HostCommand) {
        self.shared.borrow_mut().queued_commands.push(command);
    }

    /// Run `extend` on the newest command queued that the host has not
    /// drained yet (`None` when the queue is empty): a native batching its
    /// writes of one pass into the command it queued for an earlier one.
    pub fn with_last_queued_command<R>(
        &mut self,
        extend: impl FnOnce(Option<&mut HostCommand>) -> R,
    ) -> R {
        extend(self.shared.borrow_mut().queued_commands.last_mut())
    }

    /// The declared module of the chunk executing this native call, if
    /// any (None inside headerless eseq.vanilla code).
    pub fn current_module(&self) -> Option<String> {
        self.shared.borrow().current_native_module.clone()
    }

    /// Registry auto-qualification for late-bound handler-name strings
    /// (spec §5): a `bind-key` / mode handler registered from a declared
    /// module stores `module/handler` so dispatch resolves against the
    /// registering module first (the editor falls back to the flat base
    /// name when the module has no such global). Vanilla registrations
    /// stay verbatim.
    pub fn qualify_registration_name(&self, name: &str) -> String {
        match self.current_module() {
            Some(module) if !crate::modules::is_qualified(name) => {
                crate::modules::qualify(&module, name)
            }
            _ => name.to_string(),
        }
    }

    pub fn bind_key(&mut self, key: String, handler: String) {
        let handler = self.qualify_registration_name(&handler);
        self.shared.borrow_mut().lisp_bindings.insert(key, handler);
    }

    pub fn request_save(&mut self) {
        self.shared.borrow_mut().pending_save = true;
    }

    pub fn request_save_as(&mut self, path: impl Into<PathBuf>) {
        self.shared.borrow_mut().pending_save_as = Some(path.into());
    }

    pub fn request_load(&mut self) {
        self.shared.borrow_mut().pending_load = true;
    }

    pub fn request_eval_buffer(&mut self) {
        self.shared.borrow_mut().pending_eval_buffer = self.current_buffer_id();
    }

    pub fn request_reveal_widget(&mut self, buffer: String, key: String) {
        self.shared.borrow_mut().pending_widget_reveal = Some((buffer, key));
    }

    pub fn current_buffer_read_only(&self) -> bool {
        self.shared.borrow().current_buffer_read_only
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.shared.borrow_mut().pending_set_read_only = Some(read_only);
    }

    pub fn current_buffer_mode(&self) -> String {
        self.shared.borrow().current_buffer_mode.clone()
    }

    pub fn current_buffer_saves_itself(&self) -> bool {
        self.shared.borrow().current_buffer_saves_itself
    }

    pub fn define_mode(
        &mut self,
        name: String,
        read_only: bool,
        live_keys: bool,
        on_enter: Option<String>,
        on_key: Option<String>,
        inherit: Option<String>,
        on_save: Option<String>,
        describe: Option<String>,
    ) {
        // Registry auto-qualification (spec §5): a declared module's mode
        // name AND its late-bound handler strings capture the module
        // current at definition time.
        let name = self.qualify_registration_name(&name);
        let on_enter = on_enter.map(|h| self.qualify_registration_name(&h));
        let on_key = on_key.map(|h| self.qualify_registration_name(&h));
        let on_save = on_save.map(|h| self.qualify_registration_name(&h));
        let describe = describe.map(|h| self.qualify_registration_name(&h));
        // The parent reference resolves like a mode-bind-key target: module
        // first, flat fallback in the editor (resolve_mode_name), lazily at
        // lookup time so a parent declared later still links.
        let inherit = inherit.map(|m| self.qualify_registration_name(&m));
        self.shared
            .borrow_mut()
            .pending_mode_defs
            .push(PendingModeDefinition {
                name,
                read_only,
                live_keys,
                on_enter,
                on_key,
                inherit,
                on_save,
                describe,
            });
    }

    pub fn mode_bind_key(&mut self, mode: String, key: String, handler: String) {
        // Mode references qualify against the current module first; the
        // editor falls back to the flat mode name when the module has no
        // mode of that name (referencing a vanilla mode from a module).
        let mode = self.qualify_registration_name(&mode);
        let handler = self.qualify_registration_name(&handler);
        self.shared
            .borrow_mut()
            .pending_mode_bindings
            .push((mode, key, handler));
    }

    pub fn mode_add_completions(&mut self, mode: String, items: Vec<crate::mode::CompletionItem>) {
        let mode = self.qualify_registration_name(&mode);
        self.shared
            .borrow_mut()
            .pending_mode_completions
            .push((mode, items));
    }

    pub fn set_buffer_mode(&mut self, mode: String) {
        let mode = self.qualify_registration_name(&mode);
        self.shared.borrow_mut().pending_set_mode = Some(mode);
    }

    pub fn set_buffer_mode_for(&mut self, buffer_name: String, mode: String) {
        let mode = self.qualify_registration_name(&mode);
        self.shared
            .borrow_mut()
            .pending_set_mode_for
            .push((buffer_name, mode));
    }

    pub fn open_file(&mut self, path: String) {
        self.shared.borrow_mut().pending_open_file = Some(path);
    }

    pub fn create_buffer(&mut self, name: String) {
        self.shared.borrow_mut().pending_create_buffer = Some(name);
    }

    pub fn create_scratch(&mut self, name: String, text: String) {
        self.shared
            .borrow_mut()
            .pending_scratch_buffers
            .push((name, text));
    }

    pub fn switch_to_buffer(&mut self, name: String) {
        self.shared.borrow_mut().pending_switch_buffer = Some(name);
    }

    pub fn set_buffer_text(&mut self, text: String) {
        self.shared.borrow_mut().pending_set_text = Some(text);
    }

    pub fn set_buffer_lines(&mut self, lines: Vec<String>) {
        self.shared.borrow_mut().pending_set_lines = Some(lines);
    }

    pub fn set_buffer_styles(&mut self, styles: Vec<BufferTextStyle>) {
        self.shared.borrow_mut().pending_set_buffer_styles = Some(styles);
    }

    pub fn render_widget(&mut self, tree: Value) {
        freeze_widget_tree(&tree);
        self.shared
            .borrow_mut()
            .pending_widget_tree
            .replace(probed_shallow_clone("w2:render-widget", &tree));
    }

    pub fn render_widget_to_buffer(&mut self, buffer_name: String, tree: Value) {
        freeze_widget_tree(&tree);
        let source_buffer_id = self.shared.borrow().current_buffer_id;
        self.shared
            .borrow_mut()
            .pending_buffer_widget_trees
            .push(PendingUiUpdate::FullTree(PendingWidgetTree {
                source_buffer_id,
                source_file: None,
                target: EffectTarget::BufferName(buffer_name),
                tree: probed_shallow_clone("w2:render-widget-to-buffer", &tree),
                reactive_dependencies: Vec::new(),
            }));
    }

    pub fn goto_line(&mut self, line: usize) {
        self.shared.borrow_mut().pending_goto_line = Some(line);
    }

    pub fn current_line_number(&self) -> usize {
        self.shared.borrow().current_line_number
    }

    pub fn current_line_text(&self) -> String {
        self.shared.borrow().current_line_text.clone()
    }

    pub fn buffer_names(&self) -> Vec<String> {
        self.shared.borrow().buffer_names.clone()
    }

    pub fn view_buffer_names(&self, view: &str) -> Option<Vec<String>> {
        self.shared.borrow().view_buffer_names.get(view).cloned()
    }

    pub fn tile_dragging(&self) -> bool {
        self.shared.borrow().tile_dragging
    }

    pub fn hover_info(&self) -> Option<String> {
        self.shared.borrow().hover_info.clone()
    }

    pub fn view_arrangement(&self, view: &str) -> Option<Value> {
        self.shared.borrow().view_arrangements.get(view).cloned()
    }

    pub fn visible_buffer_names(&self) -> Vec<String> {
        self.shared.borrow().visible_buffer_names.clone()
    }

    pub fn buffer_infos(&self) -> Vec<SharedBufferInfo> {
        self.shared.borrow().buffer_infos.clone()
    }

    pub fn set_buffer_text_for(&mut self, name: String, text: String) {
        self.shared
            .borrow_mut()
            .pending_set_text_for
            .push((name, text));
    }

    pub fn append_buffer_text_for(&mut self, name: String, text: String, separator: String) {
        self.shared
            .borrow_mut()
            .pending_append_text_for
            .push((name, text, separator));
    }

    pub fn append_buffer_lines_for(&mut self, name: String, lines: Vec<String>) {
        self.shared
            .borrow_mut()
            .pending_append_lines_for
            .push((name, lines));
    }

    pub fn remove_buffer_lines_for(&mut self, name: String, lines: Vec<String>) {
        self.shared
            .borrow_mut()
            .pending_remove_lines_for
            .push((name, lines));
    }

    // ── Tiling operations ─────────────────────────────────────────────────

    pub fn start_theme_pick(&mut self, callback: Value) {
        self.shared.borrow_mut().pending_theme_pick = Some(callback);
    }

    pub fn show_in_side_pane(&mut self, buffer_name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::ShowInSidePane(buffer_name));
    }

    pub fn close_window_for(&mut self, buffer_name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::CloseWindowFor(buffer_name));
    }

    pub fn split_window_right(&mut self, buffer_name: Option<String>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SplitRight(buffer_name));
    }

    pub fn split_window_below(&mut self, buffer_name: Option<String>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SplitBelow(buffer_name));
    }

    pub fn delete_window(&mut self) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::DeleteWindow);
    }

    pub fn delete_other_windows(&mut self) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::DeleteOtherWindows);
    }

    /// Registers (or re-icons) a palette command group.
    pub fn register_command_group(&mut self, name: String, icon: Option<String>) {
        let groups = &mut self.shared.borrow_mut().command_groups;
        match groups.iter_mut().find(|group| group.name == name) {
            Some(group) => group.icon = icon,
            None => groups.push(CommandGroup { name, icon }),
        }
    }

    pub fn open_command_palette(&mut self, command: Option<String>) {
        self.shared.borrow_mut().pending_open_command_palette = Some(command);
    }

    pub fn open_palette_prompt(&mut self, prompt: PalettePrompt) {
        self.shared.borrow_mut().pending_palette_prompt = Some(prompt);
    }

    pub fn other_window(&mut self) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::OtherWindow);
    }

    pub fn set_layout(&mut self, spec: LayoutSpec) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetLayout(spec));
    }

    pub fn select_view(&mut self, name: String, spec: Option<LayoutSpec>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SelectView { name, spec });
    }

    pub fn delete_view(&mut self, name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::DeleteView(name));
    }

    pub fn set_titlebar(&mut self, spec: Option<TitlebarSpec>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetTitlebar(spec));
    }

    pub fn set_bottom_bar(&mut self, spec: Option<BottomBarSpec>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetBottomBar(spec));
    }

    pub fn set_overlay_buffer(&mut self, buffer: Option<String>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetOverlayBuffer(buffer));
    }

    pub fn set_buffer_footer(&mut self, buffer: String, footer: Option<FooterSpec>, top: bool) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetBufferFooter { buffer, footer, top });
    }

    pub fn set_tile_scroll(&mut self, buffer: String, left: Option<f32>, top: Option<f32>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetTileScroll { buffer, left, top });
    }

    pub fn scroll_group_reveal_keys(
        &mut self,
        buffer: String,
        group: String,
        keys: Vec<String>,
    ) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::ScrollGroupRevealKeys { buffer, group, keys });
    }

    pub fn set_window_buffer(&mut self, name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetWindowBuffer(name));
    }

    pub fn set_window_buffer_for(&mut self, current: String, new_name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetWindowBufferFor { current, new_name });
    }

    pub fn select_window_for(&mut self, name: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SelectWindowFor(name));
    }

    pub fn set_window_tabs_for(&mut self, current: String, tabs: Vec<LayoutTabSpec>) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::SetWindowTabsFor { current, tabs });
    }

    pub fn clear_window_tabs_for(&mut self, current: String) {
        self.shared
            .borrow_mut()
            .pending_tile_ops
            .push(TileOp::ClearWindowTabsFor { current });
    }

    pub fn window_hide_status(&mut self) {
        self.shared.borrow_mut().pending_window_hide_status = true;
    }

    pub fn resize_window(&mut self, delta: f64) {
        self.shared.borrow_mut().pending_resize_window = Some(delta);
    }

    pub fn cycle_view_mode(&mut self) {
        self.shared.borrow_mut().pending_cycle_view_mode = true;
    }

    pub fn toggle_line_numbers(&mut self) {
        self.shared.borrow_mut().pending_toggle_line_numbers = true;
    }

    pub fn toggle_global_line_numbers(&mut self) {
        self.shared.borrow_mut().pending_toggle_global_line_numbers = true;
    }

    pub fn set_view_mode(&mut self, mode: String) {
        self.shared.borrow_mut().pending_set_view_mode = Some(mode);
    }

    pub fn current_view_mode(&self) -> String {
        self.shared.borrow().current_view_mode.clone()
    }

    pub fn set_text_zoom(&mut self, zoom: f64) {
        self.shared.borrow_mut().pending_set_text_zoom = Some(zoom);
    }

    pub fn set_ui_zoom(&mut self, zoom: f64) {
        let mut shared = self.shared.borrow_mut();
        shared.pending_set_ui_zoom = Some(zoom);
        shared.current_ui_zoom = zoom;
    }

    pub fn ui_zoom(&self) -> f64 {
        let zoom = self.shared.borrow().current_ui_zoom;
        if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        }
    }

    pub fn show_toast(&mut self, message: String, kind: crate::host::ToastKind) {
        self.show_toast_with_progress(message, kind, None);
    }

    pub fn show_toast_with_progress(
        &mut self,
        message: String,
        kind: crate::host::ToastKind,
        progress: Option<f32>,
    ) {
        self.shared.borrow_mut().pending_toasts.push((message, kind, progress));
    }

    pub fn text_zoom(&self) -> f64 {
        let zoom = self.shared.borrow().current_text_zoom;
        if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        }
    }

    /// Queue a theme map. Several calls before the editor drains the queue
    /// merge (later keys win), so loading a theme file and then layering
    /// edits on it in one evaluation applies both.
    pub fn apply_theme(&mut self, map: Value) {
        let mut shared = self.shared.borrow_mut();
        match (&mut shared.pending_apply_theme, map) {
            (Some(Value::Map(pending)), Value::Map(next)) => pending.extend(next),
            (pending, map) => *pending = Some(map),
        }
    }

    /// The current theme with any queued `apply-theme` maps folded in: what
    /// the theme will be once the editor applies them.
    pub fn effective_theme(&self) -> crate::theme::Theme {
        let mut theme = crate::theme::current();
        if let Some(pending) = self.shared.borrow().pending_apply_theme.as_ref() {
            let inherited = crate::theme::with_inherited_slots(pending.clone(), &theme);
            crate::theme::apply_value_to(&mut theme, &inherited);
        }
        theme
    }
}

pub struct Runtime {
    vm: VM,
    pub(crate) shared: SharedBridgeState,
    sync_theme_to_global: bool,
    symbol_metadata: HashMap<String, SymbolMetadata>,
    /// Names registered as removed natives ([`Self::register_removed_native`]):
    /// still callable (to fail with a migration hint), never completed.
    removed_names: std::collections::HashSet<String>,
    symbol_revision: u64,
    cached_completion_symbols: Option<Rc<Vec<String>>>,
    cached_completion_metadata: Option<HashMap<String, SymbolMetadata>>,
    module_completion_roots: Vec<crate::hot_reload::ModuleLoadRoot>,
    cached_module_completions: Option<Vec<String>>,
    pub reactive_registry: ReactiveRegistry,
    pending_injected_reactive_invalidations: HashMap<ReactiveFieldKey, Value>,
    #[cfg(test)]
    rendered_layouts: Vec<Vec<String>>,
    pub current_layout: Option<Arc<LayoutNode>>,
    layout_revision: u64,
    dirty_widget_ids: Vec<u64>,
    force_layout_revision_bump: bool,
    deferred_layout_invalidated: bool,
    current_widget_tree: Option<Value>,
    current_committed_ui_snapshot: Option<CommittedBufferUiSnapshot>,
    current_committed_ui_snapshot_generation: u64,
    layout_cols: f32,
    layout_rows: f32,
    layout_aspect: f32,
    layout_cell_w: f32,
    layout_cell_h: f32,
    /// Whole-window viewport in the current tile's local cell coordinates
    /// (negative origin for non-top-left tiles). Set by the tiled frame
    /// builder; `None` means frame-anchored widgets fall back to the tile's
    /// own root area.
    layout_frame_viewport: Option<crate::layout::Rect>,
    layout_content_scroll: (f32, f32),
    widget_id_offset: u64,
    text_measurer: Option<Rc<dyn TextMeasurer>>,
    perf_stats: RuntimePerfStats,
    ui_work_counters: UiWorkCounters,
    last_ui_invalidation_trace: Option<UiInvalidationTrace>,
}

struct RuntimeStateSnapshot {
    vm: VmStateSnapshot,
    shared: RuntimeBridgeState,
    symbol_metadata: HashMap<String, SymbolMetadata>,
    symbol_revision: u64,
    cached_completion_symbols: Option<Rc<Vec<String>>>,
    cached_completion_metadata: Option<HashMap<String, SymbolMetadata>>,
    cached_module_completions: Option<Vec<String>>,
    reactive_registry: ReactiveRegistry,
    pending_injected_reactive_invalidations: HashMap<ReactiveFieldKey, Value>,
    current_layout: Option<Arc<LayoutNode>>,
    layout_revision: u64,
    dirty_widget_ids: Vec<u64>,
    force_layout_revision_bump: bool,
    deferred_layout_invalidated: bool,
    current_widget_tree: Option<Value>,
    current_committed_ui_snapshot: Option<CommittedBufferUiSnapshot>,
    current_committed_ui_snapshot_generation: u64,
    last_ui_invalidation_trace: Option<UiInvalidationTrace>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    pub fn new() -> Self {
        let shared = Rc::new(RefCell::new(RuntimeBridgeState::default()));
        let mut vm = VM::new(vec![]);
        register_core_natives(&mut vm);
        crate::vm::register_math_natives(&mut vm);
        register_widget_natives(&mut vm);
        let reactive_registry = ReactiveRegistry::with_float_slots(vm.reactive_float_slots.clone());
        let mut runtime = Self {
            vm,
            shared,
            sync_theme_to_global: true,
            symbol_metadata: HashMap::new(),
            removed_names: std::collections::HashSet::new(),
            symbol_revision: 0,
            cached_completion_symbols: None,
            cached_completion_metadata: None,
            module_completion_roots: Vec::new(),
            cached_module_completions: None,
            reactive_registry,
            pending_injected_reactive_invalidations: HashMap::new(),
            #[cfg(test)]
            rendered_layouts: Vec::new(),
            current_layout: None,
            layout_revision: 0,
            dirty_widget_ids: Vec::new(),
            force_layout_revision_bump: false,
            deferred_layout_invalidated: false,
            current_widget_tree: None,
            current_committed_ui_snapshot: None,
            current_committed_ui_snapshot_generation: 0,
            layout_cols: 80.0,
            layout_rows: 24.0,
            layout_aspect: 1.0,
            layout_cell_w: 1.0,
            layout_cell_h: 1.0,
            layout_frame_viewport: None,
            layout_content_scroll: (0.0, 0.0),
            widget_id_offset: 0,
            text_measurer: None,
            perf_stats: RuntimePerfStats::new(),
            ui_work_counters: UiWorkCounters::default(),
            last_ui_invalidation_trace: None,
        };
        runtime.document_builtin_symbols();
        runtime.register_reactive("THEME", crate::theme::reactive_fields(), true);
        register_audio_natives(&mut runtime);
        runtime
            .vm
            .register_native_with_vm("current-source-path", |_args, vm| {
                vm.source_manager
                    .current_source_file()
                    .map(|path| Value::String(path.display().to_string()))
                    .unwrap_or_else(|| Value::String(String::new()))
            });
        // (load path) — read through the source manager so dirty editor overlays,
        // load-stack-relative paths, and explicit `@/` cwd-relative paths
        // participate in normal evaluation.
        runtime.vm.register_native_with_vm("load", |args, vm| {
            let Some(Value::String(path_str)) = args.first() else {
                return Value::String("load: expects a string path".into());
            };
            let loaded = match vm.source_manager.load_source(path_str) {
                Ok(loaded) => loaded,
                Err(error) => {
                    let message = format!("load: {error}");
                    crate::vm::log_source_load_error("load", &message, &[]);
                    vm.source_load_errors.push(message.clone());
                    return Value::String(message);
                }
            };
            let loaded_path_display = loaded.path.display().to_string();
            let queued = vm.source_load_errors.len();
            match vm.eval_module_source(loaded.path, &loaded.text, loaded.revision) {
                Ok(v) => v.unwrap_or(Value::Bool(true)),
                Err(e) => {
                    let message = format!("load: {loaded_path_display}: eval error: {e:?}");
                    crate::vm::log_source_load_error(
                        "load",
                        &message,
                        vm.source_load_errors.get(queued..).unwrap_or_default(),
                    );
                    vm.source_load_errors.push(message.clone());
                    Value::String(message)
                }
            }
        });
        // Register SDF constructor functions that return self-quoting tagged lists.
        // These are compiled to Metal by the SDF codegen; at the Lisp level they
        // preserve their structure for later compilation.
        // Note: vec2 is already registered in vm.rs with numeric semantics — don't override it.
        for name in &["vec3", "vec4", "rgba", "material", "lighting", "shadow"] {
            let tag = name.to_string();
            runtime
                .vm
                .register_native(name, move |args| crate::vm::tagged_list(&tag, args));
        }
        // Load SDF standard library (macros for SDF primitives)
        let sdf_src = include_str!("../../../content/core/sdf-stdlib.lisp");
        if !sdf_src.trim().is_empty() {
            let _ = runtime.eval_str(sdf_src);
        }
        // Register sdf->metal: takes a quoted SDF expression, returns Metal shader string
        runtime
            .vm
            .register_native_with_vm("sdf->metal", move |args, vm| {
                let Some(val) = args.first() else {
                    return Value::String("error: sdf->metal requires 1 argument".into());
                };
                match compile_sdf_value(val, vm) {
                    Ok(result) => Value::String(result.output.shader_source),
                    Err(e) => Value::String(format!("error: {}", e)),
                }
            });
        // Register defwidget: defines a new SDF widget type
        runtime
            .vm
            .register_native_with_vm("defwidget", move |args, vm| {
                use crate::widget_render::sdf_widget::{
                    SdfWidgetDef, estimate_shadow_paint_margin, register_sdf_widget,
                };

                // Parse: (defwidget name :width W :height H :shader '(sdf/layer ...))
                let name = match args.first() {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Symbol(s)) => s.clone(),
                    _ => return Value::String("defwidget: first arg must be widget name".into()),
                };

                let mut width: f32 = 10.0;
                let mut height: f32 = 5.0;
                let mut paint_margin: f32 = 0.0;
                let mut shader_val = None;
                let mut vertex_val = None;
                let mut widget_state_names: Vec<String> = Vec::new();
                let mut array_states: Vec<crate::lang::sdf_codegen::MeshArrayState> = Vec::new();
                let mut animates = false;

                let mut i = 1;
                while i + 1 < args.len() {
                    if let Value::Keyword(key) = &args[i] {
                        match key.as_str() {
                            "width" => {
                                if let Value::Number(n) = &args[i + 1] {
                                    width = *n as f32;
                                }
                            }
                            "height" => {
                                if let Value::Number(n) = &args[i + 1] {
                                    height = *n as f32;
                                }
                            }
                            "paint-margin" => {
                                if let Value::Number(n) = &args[i + 1] {
                                    paint_margin = (*n as f32).max(0.0);
                                }
                            }
                            "shader" => {
                                shader_val = Some(args[i + 1].clone());
                            }
                            "vertex" => {
                                vertex_val = Some(args[i + 1].clone());
                            }
                            "animates" => {
                                animates = matches!(args[i + 1], Value::Bool(true));
                            }
                            "state" => {
                                // Extract state symbol names from quoted list;
                                // `(name :floats n)` is an array state.
                                if let Value::List(items) = &args[i + 1] {
                                    for item in items {
                                        match &*item.borrow() {
                                            Value::Symbol(s) => widget_state_names.push(s.clone()),
                                            entry @ Value::List(_) => match array_state_entry(entry) {
                                                Ok(array) => array_states.push(array),
                                                Err(error) => {
                                                    vm.fail_native_call(crate::vm::VMError::Instance(
                                                        format!("{name}: {error}"),
                                                    ));
                                                    return Value::Nil;
                                                }
                                            },
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            // Every state accepts refs (kind-bindings spec
                            // §7.3); `:bindable` is deprecated and ignored.
                            "bindable" => vm.warn_deprecated(
                                "defwidget :bindable",
                                crate::vm::BINDABLE_DEPRECATION,
                            ),
                            _ => {}
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }

                let Some(shader_val) = shader_val else {
                    return Value::String("defwidget: :shader is required".into());
                };

                if let Some(array) = array_states.iter().find(|array| widget_state_names.contains(&array.name)) {
                    vm.fail_native_call(crate::vm::VMError::Instance(format!(
                        "{name}: state {} declared twice", array.name
                    )));
                    return Value::Nil;
                }
                // A mesh widget is registered as an SDF widget too, for
                // layout, events and state props, with a 2-D shader that
                // paints nothing (its stages are the mesh def's).
                // A mesh widget's arrays are its mesh def's; a 2-D widget's
                // are read by its own shader.
                let flat_arrays = if vertex_val.is_none() { array_states.clone() } else { Vec::new() };
                let compiled = match &vertex_val {
                    Some(vertex_val) => compile_defwidget_mesh(
                        &name, vertex_val, &shader_val, vm, &widget_state_names, array_states, animates,
                    )
                    .map(|(mesh, plan, stub)| (stub, plan, Some(mesh))),
                    None => compile_defwidget_shader(&name, &shader_val, vm, &widget_state_names, &flat_arrays)
                        .map(|(compiled, plan)| (compiled, plan, None)),
                };
                let (compiled, plan, mesh) = match compiled {
                    Ok(compiled) => compiled,
                    Err(error) => {
                        vm.fail_native_call(crate::vm::VMError::Instance(error));
                        return Value::Nil;
                    }
                };
                // A hot reload keeps the running widget when the GPU refuses
                // the new shader: fail here, and the reload rolls back.
                if mesh.is_none()
                    && vm.is_reloading()
                    && crate::widget_render::sdf_widget::sdf_widget_shader_source(&name)
                        .is_some_and(|running| running != compiled.output.shader_source)
                    && let Err(error) = check_widget_shader(&compiled.output.shader_source)
                {
                    vm.fail_native_call(crate::vm::VMError::Instance(format!("{name}: shader error: {error}")));
                    return Value::Nil;
                }
                let paint_margin = match mesh {
                    Some(_) => 0.0,
                    None => paint_margin.max(estimate_shadow_paint_margin(&compiled.expanded_expr, width, height)),
                };
                register_sdf_widget(SdfWidgetDef {
                    name: name.clone(),
                    shader_source: compiled.output.shader_source,
                    sdf_expr: compiled.expanded_expr,
                    state_uniforms: compiled.state_symbols,
                    state: crate::widget_render::sdf_widget::SdfWidgetState {
                        names: widget_state_names,
                        plan,
                        kind_generation: std::cell::Cell::new(vm.instance_kind_schema_generation()),
                        prop_names: Vec::new(),
                    },
                    region_count: compiled.output.region_count,
                    width,
                    height,
                    paint_margin,
                    animates,
                    arrays: flat_arrays,
                });
                match mesh {
                    Some(mesh) => crate::widget_render::mesh_widget::register_mesh_widget(mesh),
                    None => crate::widget_render::mesh_widget::unregister_mesh_widget(&name),
                }
                crate::theme::note_widget_redefined(&name);
                register_defwidget_constructor(vm, &name);
                Value::Keyword(name.clone())
            });
        // (mesh-load path): an eseq-modes file as geometry for a mesh
        // widget's :geometry, a handle (dict :mesh-id id :points P :modes N
        // :freqs (...) :mass kg :radius r). A relative path is resolved
        // against the file being run, so an instrument's ui.lisp names a
        // file in its own folder.
        runtime.vm.register_native_with_vm("mesh-load", |args, vm| {
            let Some(Value::String(path)) = args.first() else {
                vm.fail_native_call(crate::vm::VMError::Instance("mesh-load: expects a path".into()));
                return Value::Nil;
            };
            let path = source_relative_path(vm, path);
            match crate::widget_render::mesh_widget::load_geometry_file(&path) {
                Ok(id) => crate::widget_render::mesh_widget::geometry_handle(id),
                Err(error) => {
                    vm.fail_native_call(crate::vm::VMError::Instance(format!("mesh-load: {error}")));
                    Value::Nil
                }
            }
        });
        // (mesh-geometry dict [previous]): geometry built in Lisp (:points
        // :triangles and optionally :normals :shapes :freqs :modes :mass)
        // checked and registered once, as a handle like mesh-load's. Given
        // the handle it replaces (a view rebuilt on every edit), that one's
        // geometry is dropped.
        runtime.vm.register_native_with_vm("mesh-geometry", |args, vm| {
            use crate::widget_render::mesh_widget::{MeshGeometry, geometry_handle, replace_geometry};
            let previous = match args.get(1) {
                Some(Value::Map(handle)) => match handle.get("mesh-id").map(|id| id.borrow().clone()) {
                    Some(Value::Number(id)) => Some(id as u64),
                    _ => None,
                },
                _ => None,
            };
            match args.first().map(MeshGeometry::from_value) {
                Some(Ok(geometry)) => geometry_handle(replace_geometry(previous, geometry)),
                Some(Err(error)) => {
                    vm.fail_native_call(crate::vm::VMError::Instance(format!("mesh-geometry: {error}")));
                    Value::Nil
                }
                None => {
                    vm.fail_native_call(crate::vm::VMError::Instance("mesh-geometry: expects a dict".into()));
                    Value::Nil
                }
            }
        });

        // Override slider natives with material-aware versions.
        // These intercept :material, compile it into an SDF shader, and set
        // __shader_type so the renderer uses the custom pipeline.
        for widget_name in &["slider", "hslider", "vslider"] {
            let wtype = widget_name.to_string();
            runtime
                .vm
                .register_ref_aware_native_with_vm(widget_name, move |args, vm| {
                    let mut widget = crate::widgets::build_widget(&wtype, args);
                    vm.qualify_widget_stable_key(&mut widget);
                    let mut widget = vm.restyle_part(widget);
                    if let Value::Map(map) = &mut widget {
                        if let Some(material_cell) = map.get("material") {
                            let material_val = material_cell.borrow().clone();
                            if !matches!(material_val, Value::Nil) {
                                let prop_keys = map.keys().cloned().collect::<Vec<_>>();
                                match compile_widget_material(&wtype, &material_val, vm, &prop_keys) {
                                    Ok(shader_name) => {
                                        if let Err(error) =
                                            fill_sdf_state_props(vm, &shader_name, map)
                                        {
                                            vm.fail_native_call(error);
                                            return Value::Nil;
                                        }
                                        if wtype == "vslider" {
                                            let origin_t = compute_origin_t(map);
                                            map.insert(
                                                crate::widget_render::sdf_widget::shader_state_prop_name("origin_t"),
                                                Rc::new(RefCell::new(Value::Number(origin_t))),
                                            );
                                        }
                                        map.insert(
                                            crate::widget_render::sdf_widget::SHADER_TYPE_PROP.to_string(),
                                            Rc::new(RefCell::new(Value::String(shader_name))),
                                        );
                                    }
                                    Err(e) => {
                                        eprintln!("{} :material compile error: {}", wtype, e);
                                    }
                                }
                            }
                        }
                    }
                    widget
                });
        }

        runtime
    }

    pub fn reactive_binding_store(&self) -> crate::reactive::ReactiveBindingStore {
        self.vm.reactive_float_slots.clone()
    }

    pub fn set_theme_sync_enabled(&mut self, enabled: bool) {
        self.sync_theme_to_global = enabled;
    }

    pub fn with_init_source(init: impl AsRef<str>) -> Self {
        let mut runtime = Self::new();
        let src = init.as_ref();
        if !src.trim().is_empty() {
            let _ = runtime.eval_str(src);
        }
        runtime
    }

    pub fn register_native<F>(&mut self, name: &str, f: F)
    where
        F: Fn(Vec<Value>, &mut NativeContext) -> NativeResult + 'static,
    {
        self.register_native_impl(name, None, None, f);
    }

    /// Register `name` as a removed native: a call fails with `message` (a
    /// migration hint), it has no docs, and completion leaves it out. An
    /// old script then learns what replaced the name instead of hitting an
    /// unbound symbol.
    pub fn register_removed_native(&mut self, name: &str, message: impl Into<String>) {
        let message = message.into();
        self.register_native(name, move |_args, _ctx| Err(message.clone()));
        self.removed_names.insert(name.to_string());
        self.invalidate_symbol_cache();
    }

    /// [`Self::register_removed_native`] for each `(name, message)`.
    pub fn register_removed_natives<'a>(
        &mut self,
        removed: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) {
        for (name, message) in removed {
            self.register_removed_native(name, message);
        }
    }

    /// Whether `name` was registered as a removed native.
    pub fn is_removed_native(&self, name: &str) -> bool {
        self.removed_names.contains(name)
    }

    pub fn register_native_with_docs<F>(
        &mut self,
        name: &str,
        signature: impl Into<String>,
        docs: impl Into<String>,
        f: F,
    ) where
        F: Fn(Vec<Value>, &mut NativeContext) -> NativeResult + 'static,
    {
        self.register_native_impl(name, Some(signature.into()), Some(docs.into()), f);
    }

    pub fn register_native_with_docs_and_keywords<F, I, S>(
        &mut self,
        name: &str,
        signature: impl Into<String>,
        docs: impl Into<String>,
        keyword_args: I,
        f: F,
    ) where
        F: Fn(Vec<Value>, &mut NativeContext) -> NativeResult + 'static,
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.register_native_impl(name, Some(signature.into()), Some(docs.into()), f);
        if let Some(metadata) = self.symbol_metadata.get_mut(name) {
            metadata.keyword_args = normalize_keyword_args(keyword_args);
        }
        self.invalidate_symbol_cache();
    }

    pub fn register_vm_native_with_docs_and_keywords<F, I, S>(
        &mut self,
        name: &str,
        signature: impl Into<String>,
        docs: impl Into<String>,
        keyword_args: I,
        f: F,
    ) where
        F: Fn(Vec<Value>, &mut crate::vm::VM) -> Value + 'static,
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.vm.register_native_with_vm(name, f);
        self.symbol_metadata.insert(
            name.to_string(),
            SymbolMetadata {
                signature: signature.into(),
                docs: docs.into(),
                keyword_args: normalize_keyword_args(keyword_args),
            },
        );
        self.invalidate_symbol_cache();
    }

    pub fn register_vm_native_with_docs<F>(
        &mut self,
        name: &str,
        signature: impl Into<String>,
        docs: impl Into<String>,
        f: F,
    ) where
        F: Fn(Vec<Value>, &mut crate::vm::VM) -> Value + 'static,
    {
        self.vm.register_native_with_vm(name, f);
        self.symbol_metadata.insert(
            name.to_string(),
            SymbolMetadata {
                signature: signature.into(),
                docs: docs.into(),
                keyword_args: Vec::new(),
            },
        );
        self.invalidate_symbol_cache();
    }

    /// Flag registered natives (e.g. from [`Self::register_vm_native_with_docs`])
    /// as taking binding refs as they are (kind-bindings spec §8); see
    /// [`crate::vm::VM::mark_natives_ref_aware`].
    pub fn mark_natives_ref_aware(&mut self, names: &[&str]) {
        self.vm.mark_natives_ref_aware(names);
    }

    pub fn add_global_store_hook(&mut self, hook: crate::vm::GlobalStoreHook) {
        self.vm.add_global_store_hook(hook);
    }

    pub fn set_inline_widget_metadata_resolver(
        &mut self,
        resolver: crate::vm::InlineWidgetMetadataResolver,
    ) {
        self.vm.set_inline_widget_metadata_resolver(resolver);
    }

    pub fn document_symbol(
        &mut self,
        name: impl Into<String>,
        signature: impl Into<String>,
        docs: impl Into<String>,
    ) {
        self.symbol_metadata.insert(
            name.into(),
            SymbolMetadata {
                signature: signature.into(),
                docs: docs.into(),
                keyword_args: Vec::new(),
            },
        );
        self.invalidate_symbol_cache();
    }

    pub fn document_symbol_with_keywords<I, S>(
        &mut self,
        name: impl Into<String>,
        signature: impl Into<String>,
        docs: impl Into<String>,
        keyword_args: I,
    ) where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.symbol_metadata.insert(
            name.into(),
            SymbolMetadata {
                signature: signature.into(),
                docs: docs.into(),
                keyword_args: normalize_keyword_args(keyword_args),
            },
        );
        self.invalidate_symbol_cache();
    }

    pub fn document_symbols(
        &mut self,
        metadata: impl IntoIterator<Item = (&'static str, &'static str, &'static str)>,
    ) {
        for (name, signature, docs) in metadata {
            self.symbol_metadata.insert(
                name.to_string(),
                SymbolMetadata {
                    signature: signature.to_string(),
                    docs: docs.to_string(),
                    keyword_args: Vec::new(),
                },
            );
        }
        self.invalidate_symbol_cache();
    }

    fn document_builtin_symbols(&mut self) {
        self.document_symbols([
            ("dict", "(dict :key value ...)", "Return a map from keyword/value pairs."),
            (
                "override",
                "(override module/name (args...) body...) | (override module/name :around (original args...) body...)",
                "Change what a function of another module (the factory's included, exported or not) does, without editing its file. The plain form replaces it; :around receives the original first, to call or not: (override eseq.mixer/strip-buttons :around (original t) (v-stack (label \"custom\") (original t))). The target is read as syntax, so qualify it with its module (or an imported alias). The override belongs to the module it is written in: re-evaluating that module replaces it rather than stacking, a reload of the target keeps it, and the newest module's override wins when two override the same function. Undo with remove-override, or switch one off with disable-override.",
            ),
            (
                "remove-override",
                "(remove-override module/name)",
                "Drop every override of module/name, at once: it is the factory's function again.",
            ),
            (
                "disable-override",
                "(disable-override module/name)",
                "Switch the overrides of module/name off, keeping them for enable-override.",
            ),
            (
                "enable-override",
                "(enable-override module/name)",
                "Switch the overrides of module/name back on.",
            ),
            (
                "disable-module-overrides",
                "(disable-module-overrides module)",
                "Switch off every override written in `module` (a bare module name), across reloads, until enable-module-overrides.",
            ),
            (
                "enable-module-overrides",
                "(enable-module-overrides module)",
                "Switch the overrides written in `module` back on.",
            ),
            (
                "override-theme-slot",
                "(override-theme-slot :slot \"widget\")",
                "Paint every box whose background is theme slot :slot with defwidget \"widget\", and every shader that reads the slot's colour (a knob's :widget-knob-filled / :widget-knob-track, a button's :button-secondary-bg, a number picker's :dropdown-bg, their :button-border) with it inlined, `slot-color` bound to that colour, while the calling module's overrides stand (detaching or disabling it reverts).",
            ),
            (
                "restyle-face",
                "(restyle-face \"knob-number-face\" \"widget\")",
                "Paint every built-in control whose face is the first name (knob-face, knob-number-face, bezel-face for buttons and number pickers, bezel-tab-face, dropdown-face, dropdown-badge-face, dropdown-chevron-face) with defwidget \"widget\" instead: the whole control, not one colour. The widget gets value_t, x/y and the states the factory face declares, by name (a knob-number's plock, default-t, origin-t). While the calling module's overrides stand (detaching or disabling it reverts). A control's own :face, or :faces (dict :knob-number-face \"widget\") on a container it is in, wins.",
            ),
            (
                "restyle",
                "(restyle \"area/part\" (lambda (node) ...))",
                "Pass every widget built with :part \"area/part\" to the function, built, and draw what it returns (usually (merge node ...)) in its place, wherever the part is built, while the calling module's overrides stand (detaching or disabling it reverts). A part may carry its subject (:track, :bus, :step) to read. (parts) lists the parts built so far.",
            ),
            (
                "parts",
                "(parts)",
                "The :part names widgets have been built with so far, sorted: what (restyle ...) can target.",
            ),
            (
                "instance-ref",
                "(instance-ref id)",
                "The live instance with this id, as a value (what a kind's :view receives as `self`), or nil. Read and write its fields with a `let`: (let ((e (instance-ref 1))) (set! e.rings (list)) e.rings).",
            ),
            (
                "describe-kind",
                "(describe-kind 'name)",
                "A kind's fields as text: group, name, type, :default, :set, :range and :doc.",
            ),
            (
                "field",
                "(field instance :name)",
                "Read field `name` of an instance, as `instance.name` does (a tracked read), for code handed a field by name.",
            ),
            (
                "set-field!",
                "(set-field! instance :name value)",
                "Write field `name` of an instance, as `(set! instance.name value)` does.",
            ),
            (
                "field-info",
                "(field-info #'instance.name) or (field-info instance :name)",
                "What the kind declares about a field: a map of :kind :field :type and, when declared, :range (lo hi), :default, :options, :doc, :settable. Nil for anything else.",
            ),
            (
                "instance-icon",
                "(instance-icon id)",
                "The :icon defwidget name of the live instance's kind, or nil.",
            ),
            (
                "instance-icon-fill",
                "(instance-icon-fill id)",
                "The :icon-fill color of the live instance's kind, or nil: pass it as a tab's :icon-fill.",
            ),
            (
                "drop-instance",
                "(drop-instance x)",
                "Drop a view-local instance (it turns stale and its constructor's readers re-run); whether it was live. Host and singleton instances are an error.",
            ),
            (
                "rerender-log!",
                "(rerender-log! on)",
                "Turn the re-render reason log on or off; read it with (rerender-reasons).",
            ),
            (
                "rerender-reasons",
                "(rerender-reasons)",
                "The re-render reason log's lines since the last call, oldest first (see rerender-log!).",
            ),
            (
                "module-loaded?",
                "(module-loaded? \"eseq.sequencer\")",
                "Whether that module has been loaded, so a library can call an optional module only under a root that loads it.",
            ),
            (
                "setopt-by-name",
                "(setopt-by-name \"module/name\" value)",
                "Set a defcustom (or defstate) by its registration name string, as setopt does: `module/name`, or the bare name in a file without (module …).",
            ),
            (
                "read-string",
                "(read-string text)",
                "One s-expression of data read from text, never evaluated; nil when the text is not exactly one piece of data.",
            ),
            (
                "clipboard-write",
                "(clipboard-write text)",
                "Put text on the system clipboard; true when it was taken.",
            ),
            ("number?", "(number? x)", "Whether x is a number."),
            ("string?", "(string? x)", "Whether x is a string."),
            ("map?", "(map? x)", "Whether x is a map (a dict)."),
            ("list?", "(list? x)", "Whether x is a list."),
            (
                "current-source-path",
                "(current-source-path)",
                "The path of the file being evaluated, or \"\" outside a file.",
            ),
            (
                "ui/style",
                "(ui/style :state style-map ...)",
                "Return a widget style map, commonly keyed by :pressed, :hover, or :focused.",
            ),
            (
                "box",
                "(box :background value :background-color color :border-color color :border-width px :corner-radius px :padding cells :width cells :height cells :aspect ratio :align mode :h-align mode :v-align mode :flex weight :selected bool :selected-background-color color :selected-border-color color :muted bool :muted-background-color color :muted-border-color color :drop-hover-background-color color :drop-hover-border-color color :drag-type type :drag-payload value :drag-modifier modifier :capture-pointer bool :hidden-drag bool :cursor mode :focusable bool :focus-decoration :corners :focus-color color :key value :on-click callback :on-right-click callback :on-double-click callback :on-drag callback :on-drop callback :on-mouse-down callback :on-mouse-up callback child ...)",
                "Create a layout container with optional background, border, interaction, drag/drop, and selection styling.",
            ),
            (
                "context-menu",
                "(context-menu :is-open bool :anchor-col cells :anchor-row cells :on-close callback child ...)",
                "Pointer-anchored action-menu overlay: opens at the anchor, flips/clamps to stay on screen, closes on Escape, outside click, or item selection.",
            ),
            (
                "popover",
                "(popover :is-open bool :anchor point :anchor-col cells :anchor-row cells :placement :above|:below :width cells :height cells :width-px px :height-px px :padding cells :on-close callback child)",
                "Anchored floating panel overlay with arbitrary widget children and no scrim: opens at the anchor, flips/clamps to stay on screen, traps focus, and closes on Escape or outside click.",
            ),
            (
                "menu-item",
                "(menu-item \"label\" :icon name :icon-color color :shortcut text :disabled bool :checked bool :on-select callback child ...)",
                "One context-menu row with optional checkmark, leading icon (a button :icon name, tinted by :icon-color), and shortcut. Child menu rows form a submenu opened by hover or Right; leaf selection closes the whole menu.",
            ),
            (
                "menu-separator",
                "(menu-separator)",
                "A horizontal divider row inside a context-menu.",
            ),
            (
                "get",
                "(get collection :key)",
                "Return a value from a map or keyword/value list, or nil when missing.",
            ),
            (
                "reactive-value",
                "(reactive-value x)",
                "Deprecated: returns x (a value position reads a binding already). Warns once; will be removed.",
            ),
            (
                "subtree-owner",
                "(subtree-owner key callback)",
                "Evaluate callback while assigning stable ownership to the generated widget subtree.",
            ),
            ("merge", "(merge map :key value ...)", "Return a copy of map with keyword/value overrides applied."),
            ("keys", "(keys map)", "Return the map keys as keywords."),
            ("first", "(first list)", "Return the first list item, or nil."),
            ("rest", "(rest list)", "Return a list without its first item."),
            ("cons", "(cons value list)", "Return a new list with value prepended."),
            ("len", "(len list-or-string)", "Return the length of a list or string."),
            ("append", "(append list ...)", "Concatenate lists."),
            ("list", "(list value ...)", "Return a list containing the arguments."),
            ("empty?", "(empty? value)", "Return whether a list, string, map, or nil is empty."),
            ("set-nth", "(set-nth list index value)", "Return a copy of list with the 0-based item replaced."),
            ("each", "(each list owner-path callback)", "Map over a list with item index and optional widget ownership metadata."),
            ("apply", "(apply callback arg ... list)", "Call callback with the args followed by the items of list."),
            ("map", "(map callback list)", "Return a list containing callback applied to each item."),
            ("filter", "(filter callback list)", "Return list items for which callback is truthy."),
            ("find-by-key", "(find-by-key list :key value)", "Return the first map in list whose :key field equals value, or nil."),
            ("reduce", "(reduce callback initial list)", "Reduce list by calling callback with accumulator and item."),
            ("for-each", "(for-each callback list)", "Call callback for each item and return nil."),
            ("defhook", "(defhook \"name\")", "Declare an extension hook and define a function of that name that runs its listeners."),
            ("add-hook", "(add-hook \"name\" \"entry-key\" callback)", "Register a hook listener; re-adding the same entry-key replaces it in place."),
            ("remove-hook", "(remove-hook \"name\" \"entry-key\")", "Remove the hook listener registered under entry-key."),
            ("run-hook", "(run-hook \"name\" args...)", "Run every listener registered on a hook, in registration order."),
            ("zip", "(zip list ...)", "Return rows formed from the corresponding items of each list."),
            ("nth", "(nth list index)", "Return the 0-based list item, or nil."),
            ("reverse", "(reverse list)", "Return a reversed copy of list."),
            ("chunks", "(chunks list size)", "Split list into sub-lists of up to size items."),
            ("range", "(range end) or (range start end)", "Return integer numbers in the half-open range."),
            ("rand-int", "(rand-int end) or (rand-int start end)", "Return a pseudo-random integer in the half-open range."),
            ("not", "(not value)", "Return true when value is nil, false, or missing."),
            ("str", "(str value ...)", "Concatenate values as display strings."),
            ("substring", "(substring string start [end])", "Return a character-indexed substring."),
            ("str-contains?", "(str-contains? haystack needle)", "Return whether haystack contains needle, case-insensitively."),
            ("gensym", "(gensym base)", "Return a deterministic symbol unique to the current macro expansion site."),
            ("macroexpand", "(macroexpand 'form)", "Return the fully expanded syntax for a quoted form in the authoring VM."),
            ("source", "(source value ...)", "Concatenate values as Lisp source text."),
            ("pp-str", "(pp-str form [width])", "Print data as Lisp source, broken to width (default 96)."),
            ("pp-forms", "(pp-forms forms [width])", "Print each form as Lisp source on its own line(s)."),
            ("symbol", "(symbol part ...)", "Return a symbol named by concatenating strings, symbols and numbers."),
            ("fmt", "(fmt template value ...)", "Format values into {} placeholders in template."),
            ("abs", "(abs x)", "Return the absolute value."),
            ("sqrt", "(sqrt x)", "Return the square root."),
            ("log", "(log x)", "Return the natural logarithm."),
            ("exp", "(exp x)", "Return e raised to x."),
            ("sin", "(sin x)", "Return sine in radians."),
            ("cos", "(cos x)", "Return cosine in radians."),
            ("floor", "(floor x)", "Round down to an integer value."),
            ("ceil", "(ceil x)", "Round up to an integer value."),
            ("round", "(round x)", "Round to the nearest integer value."),
            ("fract", "(fract x)", "Return the fractional part."),
            ("pow", "(pow base exponent)", "Return base raised to exponent."),
            ("atan2", "(atan2 y x)", "Return the angle of vector x/y in radians."),
            ("bessel-j", "(bessel-j m x)", "Bessel function of the first kind J_m(x), integer order m."),
            ("bessel-i", "(bessel-i m x)", "Modified Bessel function of the first kind I_m(x), integer order m."),
            ("mod", "(mod a b)", "Return the floating-point remainder of a divided by b."),
            ("clamp", "(clamp value low high)", "Clamp value to the inclusive numeric range."),
            ("mix", "(mix a b t)", "Linearly interpolate between a and b by t."),
            ("smoothstep", "(smoothstep edge0 edge1 x)", "Return smooth Hermite interpolation between two edges."),
            ("bit-and", "(bit-and a b ...)", "Bitwise AND of two or more numbers as unsigned 32-bit integers."),
            ("bit-or", "(bit-or a b ...)", "Bitwise OR of two or more numbers as unsigned 32-bit integers."),
            ("bit-xor", "(bit-xor a b ...)", "Bitwise XOR of two or more numbers as unsigned 32-bit integers."),
            ("bit-not", "(bit-not x)", "Bitwise NOT of x as an unsigned 32-bit integer."),
            ("shl", "(shl x n)", "Shift x left by n bits (n masked to 0..31), wrapping to 32 bits."),
            ("shr", "(shr x n)", "Logical right shift of x by n bits (n masked to 0..31)."),
            ("vec2", "(vec2 x y)", "Return a two-number vector list."),
            ("length", "(length vec2)", "Return the length of a two-number vector."),
            ("dot", "(dot a b)", "Return the dot product of two vec2 lists."),
            (
                "load",
                "(load path)",
                "Read and evaluate a Lisp file. Relative paths follow the loading file; @/ paths follow the process working directory.",
            ),
            ("sdf->metal", "(sdf->metal sdf-expr)", "Compile a quoted SDF expression to Metal shader source."),
            ("vec3", "(vec3 x y z)", "Return a tagged SDF vec3 expression."),
            ("vec4", "(vec4 x y z w)", "Return a tagged SDF vec4 expression."),
            ("rgba", "(rgba r g b a)", "Return a tagged SDF color expression."),
            ("rgb", "(rgb r g b)", "Return the color (rgb r g b): the value of an :rgb kind field, usable wherever a color is."),
            // Shader-native forms are interpreted by sdf_codegen, so they have
            // no VM global or macro entry for completion to discover.
            ("sdf/layer", "(sdf/layer shape ...)", "Composite SDF colors in order, with later shapes painted over earlier ones."),
            ("sdf/fill", "(sdf/fill distance material-or-color)", "Fill a signed distance shape and allocate an interactive hit region."),
            ("sdf/paint", "(sdf/paint distance material-or-color)", "Paint a signed distance shape without allocating a new hit region."),
            ("sdf/region", "(sdf/region :name visible-distance material-or-color [hit-distance])", "Name an interactive shape, optionally using separate hit geometry."),
            ("sdf/stroke", "(sdf/stroke distance half-width color)", "Stroke a signed distance shape; width is the half-width in drawing units."),
            ("sdf/ellipse", "(sdf/ellipse radius-x radius-y)", "Euclidean signed distance to an ellipse centered at the origin; radii are half-extents."),
            ("sdf/stroke-px", "(sdf/stroke-px distance width-px color)", "Stroke a signed distance shape with a full width in render-target pixels."),
            ("normalize", "(normalize vector)", "Normalize a vector in a shader expression."),
            ("fwidth", "(fwidth value)", "Return the sum of absolute screen-space derivatives in a shader expression."),
        ]);

        self.document_symbol_with_keywords(
            "defwidget",
            "(defwidget name :width w :height h :state (name ...) :paint-margin margin :animates bool :shader expr)",
            "Register an SDF-backed widget constructor. The shader and state names are automatically quoted; every state accepts a binding (#'t.volume). (:bindable is deprecated and ignored.)",
            ["width", "height", "state", "paint-margin", "animates", "shader"],
        );
        self.document_symbol_with_keywords(
            "material",
            "(material :color color [:shadow shadow] [:lighting lighting])",
            "Describe an SDF fill or paint material. Color is required; shadow and lighting are optional.",
            ["color", "shadow", "lighting"],
        );
        self.document_symbol_with_keywords(
            "lighting",
            "(lighting :edge-min min :edge-max max [:eps eps] [:light direction] [:shininess value] [:bump expression])",
            "Describe SDF surface lighting. Edge bounds control the height field used to estimate the normal.",
            ["edge-min", "edge-max", "eps", "light", "shininess", "bump"],
        );
        self.document_symbol_with_keywords(
            "shadow",
            "(shadow :color color :blur blur [:offset (vec2 x y)] [:spread spread])",
            "Describe an SDF shadow. Color and blur are required; offset and spread are optional.",
            ["color", "blur", "offset", "spread"],
        );

        for &widget in crate::widgets::BUILTIN_WIDGET_NAMES {
            let definition = crate::widget_render::widget_definition(widget).or_else(|| {
                if widget == "select" {
                    // `select` is the lightweight constructor alias for dropdowns.
                    crate::widget_render::widget_definition("dropdown")
                } else {
                    None
                }
            });
            let metadata = self
                .symbol_metadata
                .entry(widget.to_string())
                .or_insert_with(|| SymbolMetadata {
                    signature: format!("({widget} [children-or-props ...])"),
                    docs: format!("Construct a {widget} UI widget map."),
                    keyword_args: Vec::new(),
                });
            if let Some(definition) = definition {
                if !definition.doc().is_empty() {
                    metadata.docs = definition.doc().to_string();
                }
                let props = definition.completion_props();
                if !props.is_empty() {
                    metadata.keyword_args = normalize_keyword_args(props.iter().copied());
                }
            }
        }
        self.invalidate_symbol_cache();
    }

    fn register_native_impl<F>(
        &mut self,
        name: &str,
        signature: Option<String>,
        docs: Option<String>,
        f: F,
    ) where
        F: Fn(Vec<Value>, &mut NativeContext) -> NativeResult + 'static,
    {
        let shared = self.shared.clone();
        self.vm.register_native_with_vm(name, move |args, vm| {
            // Stamp the executing chunk's module so registration natives
            // (bind-key, define-mode, …) can qualify late-bound handler
            // names against the module current at their call site (spec §5).
            let module = vm.current_module_name();
            shared.borrow_mut().current_native_module =
                (module != crate::modules::IMPLICIT_MODULE).then(|| module.to_string());
            let mut ctx = NativeContext::new(shared.clone());
            let result = f(args, &mut ctx);
            // A read that failed still depended on its source: when the
            // source changes, the failing reader must get another chance.
            for field in std::mem::take(&mut ctx.reactive_reads) {
                vm.inject_reactive_read(&field.namespace, &field.field);
            }
            let result = result.and_then(|value| {
                for schema in std::mem::take(&mut ctx.instance_kinds) {
                    vm.register_instance_kind(schema).map_err(|error| error.to_string())?;
                }
                Ok(value)
            });
            match result {
                Ok(value) => {
                    for (namespace, field, value) in ctx.reactive_sets {
                        vm.host_reactive_set(&namespace, &field, value);
                    }
                    for (field, generation) in ctx.reactive_invalidations {
                        vm.invalidate_injected_reactive_source(
                            &field.namespace,
                            &field.field,
                            generation,
                        );
                    }
                    value
                }
                Err(error) => {
                    ctx.set_status(format!("Error: {error}"));
                    Value::Bool(false)
                }
            }
        });
        if let (Some(signature), Some(docs)) = (signature, docs) {
            self.symbol_metadata
                .insert(name.to_string(), SymbolMetadata {
                    signature,
                    docs,
                    keyword_args: Vec::new(),
                });
        }
        self.invalidate_symbol_cache();
    }

    pub fn macros(&self) -> &std::collections::HashMap<String, crate::compiler::MacroDef> {
        &self.vm.macros
    }

    pub(crate) fn expand_macros_expression(
        &mut self,
        expr: &crate::parser::Expression,
    ) -> Result<crate::parser::Expression, String> {
        self.vm.expand_macros_expression(expr)
    }

    #[cfg(test)]
    pub(crate) fn plan_sdf_widget_state(
        &self,
        widget: &str,
        state_names: &[String],
        shader: &crate::parser::Expression,
    ) -> Result<crate::vm::SdfStatePlan, String> {
        self.vm.plan_sdf_widget_state(widget, state_names, shader)
    }

    /// Modules declared via `(module NAME)` → declaring file, if any
    /// (module-system spec §2/§4).
    pub fn declared_modules(
        &self,
    ) -> &std::collections::HashMap<String, Option<std::path::PathBuf>> {
        &self.vm.declared_modules
    }

    fn snapshot_state(&self) -> RuntimeStateSnapshot {
        RuntimeStateSnapshot {
            vm: self.vm.snapshot_state(),
            shared: self.shared.borrow().clone(),
            symbol_metadata: self.symbol_metadata.clone(),
            symbol_revision: self.symbol_revision,
            cached_completion_symbols: self.cached_completion_symbols.clone(),
            cached_completion_metadata: self.cached_completion_metadata.clone(),
            cached_module_completions: self.cached_module_completions.clone(),
            reactive_registry: self.reactive_registry.clone(),
            pending_injected_reactive_invalidations: self
                .pending_injected_reactive_invalidations
                .clone(),
            current_layout: self.current_layout.clone(),
            layout_revision: self.layout_revision,
            dirty_widget_ids: self.dirty_widget_ids.clone(),
            force_layout_revision_bump: self.force_layout_revision_bump,
            deferred_layout_invalidated: self.deferred_layout_invalidated,
            current_widget_tree: self.current_widget_tree.clone(),
            current_committed_ui_snapshot: self.current_committed_ui_snapshot.clone(),
            current_committed_ui_snapshot_generation: self.current_committed_ui_snapshot_generation,
            last_ui_invalidation_trace: self.last_ui_invalidation_trace.clone(),
        }
    }

    fn restore_state(&mut self, snapshot: RuntimeStateSnapshot) {
        self.vm.restore_state(snapshot.vm);
        *self.shared.borrow_mut() = snapshot.shared;
        self.symbol_metadata = snapshot.symbol_metadata;
        self.symbol_revision = snapshot.symbol_revision;
        self.cached_completion_symbols = snapshot.cached_completion_symbols;
        self.cached_completion_metadata = snapshot.cached_completion_metadata;
        self.cached_module_completions = snapshot.cached_module_completions;
        self.reactive_registry = snapshot.reactive_registry;
        self.pending_injected_reactive_invalidations =
            snapshot.pending_injected_reactive_invalidations;
        self.current_layout = snapshot.current_layout;
        self.layout_revision = snapshot.layout_revision;
        self.dirty_widget_ids = snapshot.dirty_widget_ids;
        self.force_layout_revision_bump = snapshot.force_layout_revision_bump;
        self.deferred_layout_invalidated = snapshot.deferred_layout_invalidated;
        self.current_widget_tree = snapshot.current_widget_tree;
        self.current_committed_ui_snapshot = snapshot.current_committed_ui_snapshot;
        self.current_committed_ui_snapshot_generation =
            snapshot.current_committed_ui_snapshot_generation;
        self.last_ui_invalidation_trace = snapshot.last_ui_invalidation_trace;
    }

    /// Set the root used by `@/` load paths. Embedding applications should
    /// point this at their immutable factory content root.
    pub fn set_load_root(&mut self, root: std::path::PathBuf) {
        self.vm.source_manager.set_cwd(root);
    }

    /// Configure ordered module import roots. This is separate from the raw
    /// `(load …)` root so user modules can shadow package and factory modules
    /// without changing relative loads inside any source file.
    /// Drain module/source load errors accumulated by `(import …)` /
    /// `(load …)` evaluated through `eval_str`, which (unlike the
    /// path-based eval entry points) does not consume them itself. Callers
    /// that programmatically import modules use this to fail loudly and to
    /// keep a stale entry from poisoning a later path-based eval.
    pub fn take_source_load_errors(&mut self) -> Vec<String> {
        self.vm.take_source_load_errors()
    }

    /// How many source diagnostics are recorded; the path-based eval entry
    /// points move load errors there, so a caller reads this before an eval
    /// and [`Self::source_diagnostics_since`] after it to report that eval's.
    pub fn source_diagnostics_len(&self) -> usize {
        self.vm.source_manager.diagnostics_len()
    }

    pub fn source_diagnostics_since(&self, seen: usize) -> Vec<String> {
        self.vm.source_manager.diagnostics_since(seen)
    }

    /// See [`crate::vm::VM::override_modules`].
    pub fn override_modules(&self) -> std::collections::BTreeMap<String, bool> {
        self.vm.override_modules()
    }

    /// Switch `module`'s overrides on or off because something does or
    /// does not attach its package; see
    /// [`crate::vm::VM::unattached_override_modules`].
    pub fn set_module_attached(&mut self, module: &str, attached: bool) -> Result<(), String> {
        let form = format!("({}-module-overrides {module})", if attached { "enable" } else { "disable" });
        self.eval_str(&form).map_err(|error| format!("{form}: {error:?}"))?;
        if !attached {
            self.vm.unattached_override_modules.insert(module.to_string());
        }
        Ok(())
    }

    /// Whether `module` is off only because nothing attaches its package.
    pub fn is_module_unattached(&self, module: &str) -> bool {
        self.vm.unattached_override_modules.contains(module)
    }

    /// See [`crate::vm::VM::remove_module_overrides`].
    pub fn remove_module_overrides(&mut self, module: &str) -> Vec<String> {
        self.vm.remove_module_overrides(module)
    }

    /// Path-based evals judge a source by the load errors its own `import` /
    /// `load` forms raise. Anything already queued came from an earlier
    /// `eval_str` (an interactive `(import …)` that failed and returned its
    /// message as the value); left in place it failed every later reload, and
    /// the rollback snapshot re-queued it, so it never cleared (eseq-750i).
    fn discard_stale_source_load_errors(&mut self) {
        let _ = self.vm.take_source_load_errors();
    }

    pub fn set_module_load_path(&mut self, roots: Vec<std::path::PathBuf>) {
        self.set_scoped_module_load_path(
            roots
                .into_iter()
                .map(|path| crate::hot_reload::ModuleLoadRoot {
                    path,
                    module_prefix: None,
                })
                .collect(),
        );
    }

    pub fn set_scoped_module_load_path(
        &mut self,
        roots: Vec<crate::hot_reload::ModuleLoadRoot>,
    ) {
        self.vm.source_manager.set_scoped_module_load_roots(roots.clone());
        self.module_completion_roots = roots;
        self.invalidate_symbol_cache();
    }

    /// Read a module for editor navigation without importing/evaluating it.
    pub fn module_source_for_navigation(
        &self,
        module: &str,
        importer: Option<&std::path::Path>,
        overlays: Vec<SourceOverlay>,
    ) -> Result<crate::hot_reload::LoadedSource, String> {
        self.vm.source_manager.module_source_for_navigation(module, importer, overlays)
    }

    pub fn exclude_module_alias_scan_root(&mut self, root: std::path::PathBuf) {
        self.vm.source_manager.exclude_module_alias_scan_root(root);
    }

    /// See [`crate::vm::VM::begin_host_function_profile`].
    pub fn begin_host_function_profile(&mut self) {
        self.vm.begin_host_function_profile();
    }

    /// See [`crate::vm::VM::finish_host_function_profile`].
    pub fn finish_host_function_profile(&mut self) -> Vec<crate::vm::LispFunctionTiming> {
        self.vm.finish_host_function_profile()
    }

    pub fn eval_str(&mut self, src: &str) -> Result<Option<Value>, crate::vm::VMError> {
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.set_current_effect_context(current_buffer_id);
        self.vm.begin_inline_widget_capture();
        if src.contains("(effect") || src.contains("(effect-buffer") {
            self.clear_layout_effects();
        }

        let result = self.vm.eval_str(src);
        if result.is_ok() {
            self.publish_inline_widget_capture(current_buffer_id, false);
            self.flush_vm_reactive_sets();
            if self.sync_theme_to_global {
                self.sync_theme_from_vm();
            }
            self.invalidate_symbol_cache();
            self.flush_widget_trees();
        }
        result
    }

    pub fn eval_source_at_path(
        &mut self,
        path: PathBuf,
        source: &str,
    ) -> Result<Option<Value>, crate::vm::VMError> {
        self.discard_stale_source_load_errors();
        let source_buffer_id = self.source_buffer_id_for_path(Some(&path));
        self.vm.set_current_effect_context(source_buffer_id);
        self.vm.begin_inline_widget_capture();
        let path = self.vm.source_manager.canonicalize_path(&path);
        let revision = crate::hot_reload::hash_source(source);
        let result = self.vm.eval_module_source(path.clone(), source, revision);
        let load_errors = self.vm.take_source_load_errors();
        if !load_errors.is_empty() {
            for error in load_errors {
                self.vm.source_manager.push_diagnostic(error);
            }
            let _ = self.vm.take_inline_widgets();
            self.vm.forget_comment_docs(&path);
            return Err(crate::vm::VMError::CompileError);
        }
        if result.is_ok() {
            self.publish_inline_widget_capture(source_buffer_id, true);
            self.flush_vm_reactive_sets();
            if self.sync_theme_to_global {
                self.sync_theme_from_vm();
            }
            self.invalidate_symbol_cache();
            self.flush_widget_trees();
        }
        result
    }

    pub fn eval_source_transactional(
        &mut self,
        path: Option<PathBuf>,
        source: &str,
        overlays: Vec<SourceOverlay>,
    ) -> ReloadReport {
        self.discard_stale_source_load_errors();
        let snapshot = self.snapshot_state();
        let source_buffer_id = self.source_buffer_id_for_path(path.as_deref());
        self.vm.set_current_effect_context(source_buffer_id);
        self.vm.source_manager.set_overlays(overlays);
        self.vm.source_manager.begin_transaction();
        self.vm.set_preserve_state_on_redefinition(true);
        self.vm.begin_import_pass();
        self.vm.begin_inline_widget_capture();

        let requested_path = path
            .as_ref()
            .map(|path| self.vm.source_manager.canonicalize_path(path));
        let mut evaluated_path = requested_path.clone();
        let mut eval_source = source.to_string();
        let mut eval_revision = crate::hot_reload::hash_source(source);

        if let Some(requested) = requested_path.as_ref() {
            if let Some(root) = self.vm.source_manager.owner_root_for(requested)
                && root != *requested
            {
                match self.vm.source_manager.source_for_path(&root) {
                    Ok(loaded) => {
                        evaluated_path = Some(loaded.path);
                        eval_source = loaded.text;
                        eval_revision = loaded.revision;
                    }
                    Err(error) => {
                        self.restore_state(snapshot);
                        return ReloadReport {
                            success: false,
                            requested_path,
                            evaluated_path: Some(root),
                            diagnostics: vec![format!("Lisp reload failed: {error}")],
                            ..ReloadReport::default()
                        };
                    }
                }
            }
        }

        let eval_result = if let Some(path) = evaluated_path.clone() {
            if eval_source.contains("(effect") || eval_source.contains("(effect-buffer") {
                self.vm.clear_effects_for_module(&path);
            }
            self.vm
                .eval_module_source(path, &eval_source, eval_revision)
        } else {
            self.vm.eval_str(&eval_source)
        };

        let eval_result = eval_result.and_then(|value| {
            let load_errors = self.vm.take_source_load_errors();
            if !load_errors.is_empty() {
                for error in load_errors {
                    self.vm.source_manager.push_diagnostic(error);
                }
                return Err(crate::vm::VMError::CompileError);
            }
            Ok(value)
        });

        if let Err(error) = eval_result {
            let diagnostics = self.vm.source_manager.diagnostics();
            self.restore_state(snapshot);
            return ReloadReport {
                success: false,
                requested_path,
                evaluated_path,
                diagnostics: if diagnostics.is_empty() {
                    vec![format!("Lisp reload failed: {error:?}")]
                } else {
                    diagnostics
                },
                ..ReloadReport::default()
            };
        }

        let mut changed_symbols = self.vm.source_manager.changed_symbols();
        if evaluated_path.is_none() {
            // A pathless buffer (*scratch*, a host-driven `(import …)`) never
            // reaches the module graph, so its own `def`/`override` forms
            // were invisible here: an `(override eseq.mixer/x …)` evaluated
            // from *scratch* registered but no dependent repainted. Count the
            // source's authored definitions and override targets the way a
            // file-backed unit does, in every spelling a dependent may have
            // recorded.
            if let Ok(authored) = crate::hot_reload::extract_defined_symbols_from_source(&eval_source) {
                let declared = crate::modules::inspect_exports(&eval_source)
                    .ok()
                    .and_then(|(module, _)| module);
                for name in authored {
                    if crate::modules::is_qualified(&name) {
                        changed_symbols.insert(name);
                        continue;
                    }
                    changed_symbols.insert(crate::modules::qualify(
                        crate::modules::IMPLICIT_MODULE,
                        &name,
                    ));
                    if let Some(module) = declared.as_deref() {
                        changed_symbols.insert(crate::modules::qualify(module, &name));
                    }
                    changed_symbols.insert(name);
                }
            }
        }
        let mut rerendered_roots = self.vm.mark_effects_depending_on_symbols(&changed_symbols);
        if let Err(error) = self.vm.rerender_dirty_effects() {
            let diagnostics = vec![format!("Lisp render-root reload failed: {error:?}")];
            self.restore_state(snapshot);
            return ReloadReport {
                success: false,
                requested_path,
                evaluated_path,
                diagnostics,
                ..ReloadReport::default()
            };
        }

        if self.sync_theme_to_global {
            self.sync_theme_from_vm();
        }
        self.invalidate_symbol_cache();
        self.flush_widget_trees();
        self.publish_inline_widget_capture(source_buffer_id, true);
        self.vm.set_preserve_state_on_redefinition(false);

        let mut changed_symbols = changed_symbols.into_iter().collect::<Vec<_>>();
        changed_symbols.sort();
        rerendered_roots.sort();
        rerendered_roots.dedup();
        ReloadReport {
            success: true,
            requested_path,
            evaluated_path,
            changed_symbols,
            rerendered_roots,
            diagnostics: self.vm.source_manager.diagnostics(),
        }
    }

    fn publish_inline_widget_capture(
        &mut self,
        source_buffer_id: Option<BufferId>,
        replace_even_empty: bool,
    ) {
        let widgets = self.vm.take_inline_widgets();
        if !replace_even_empty && widgets.is_empty() {
            return;
        }
        if std::env::var("ESEQ_INLINE_TRACE").is_ok_and(|value| value != "0") {
            eprintln!(
                "[inline-widgets] publish source_buffer_id={source_buffer_id:?} count={} replace_even_empty={replace_even_empty}",
                widgets.len()
            );
        }
        let Some(source_buffer_id) = source_buffer_id else {
            return;
        };
        self.shared.borrow_mut().pending_inline_widgets = Some(PendingInlineWidgets {
            source_buffer_id,
            widgets,
        });
    }

    fn source_buffer_id_for_path(
        &self,
        requested_path: Option<&std::path::Path>,
    ) -> Option<BufferId> {
        let shared = self.shared.borrow();
        let buffer_id = shared.current_buffer_id?;
        let Some(requested_path) = requested_path else {
            return Some(buffer_id);
        };
        let current_buffer_path = shared.current_buffer_path.as_deref()?;
        let current_path = self
            .vm
            .source_manager
            .canonicalize_path(current_buffer_path);
        let requested_path = self.vm.source_manager.canonicalize_path(requested_path);
        (current_path == requested_path).then_some(buffer_id)
    }

    pub fn reload_paths_transactional(
        &mut self,
        paths: Vec<PathBuf>,
        overlays: Vec<SourceOverlay>,
    ) -> ReloadReport {
        self.discard_stale_source_load_errors();
        let snapshot = self.snapshot_state();
        self.vm.set_current_effect_context(None);
        self.vm.begin_import_pass();
        self.vm.begin_inline_widget_capture();
        self.vm.source_manager.set_overlays(overlays);
        self.vm.source_manager.begin_transaction();
        self.vm.set_preserve_state_on_redefinition(true);

        let mut requested_paths = paths
            .into_iter()
            .map(|path| self.vm.source_manager.canonicalize_path(&path))
            .collect::<Vec<_>>();
        requested_paths.sort();
        requested_paths.dedup();

        let mut eval_targets = Vec::new();
        for requested in &requested_paths {
            let target = self
                .vm
                .source_manager
                .owner_root_for(requested)
                .unwrap_or_else(|| requested.clone());
            if !eval_targets.contains(&target) {
                eval_targets.push(target);
            }
        }

        let mut evaluated_path = None;
        for target in eval_targets {
            let loaded = match self.vm.source_manager.source_for_path(&target) {
                Ok(loaded) => loaded,
                Err(error) => {
                    self.restore_state(snapshot);
                    return ReloadReport {
                        success: false,
                        requested_path: requested_paths.first().cloned(),
                        evaluated_path: Some(target),
                        diagnostics: vec![format!("Lisp reload failed: {error}")],
                        ..ReloadReport::default()
                    };
                }
            };
            evaluated_path = Some(loaded.path.clone());
            if loaded.text.contains("(effect") || loaded.text.contains("(effect-buffer") {
                self.vm.clear_effects_for_module(&loaded.path);
            }
            if let Err(error) =
                self.vm
                    .eval_module_source(loaded.path, &loaded.text, loaded.revision)
            {
                let diagnostics = self.vm.source_manager.diagnostics();
                self.restore_state(snapshot);
                return ReloadReport {
                    success: false,
                    requested_path: requested_paths.first().cloned(),
                    evaluated_path,
                    diagnostics: if diagnostics.is_empty() {
                        vec![format!("Lisp reload failed: {error:?}")]
                    } else {
                        diagnostics
                    },
                    ..ReloadReport::default()
                };
            }
        }

        let load_errors = self.vm.take_source_load_errors();
        if !load_errors.is_empty() {
            for error in load_errors {
                self.vm.source_manager.push_diagnostic(error);
            }
            let diagnostics = self.vm.source_manager.diagnostics();
            self.restore_state(snapshot);
            return ReloadReport {
                success: false,
                requested_path: requested_paths.first().cloned(),
                evaluated_path,
                diagnostics,
                ..ReloadReport::default()
            };
        }

        let changed_symbols = self.vm.source_manager.changed_symbols();
        let mut rerendered_roots = self.vm.mark_effects_depending_on_symbols(&changed_symbols);
        if let Err(error) = self.vm.rerender_dirty_effects() {
            self.restore_state(snapshot);
            return ReloadReport {
                success: false,
                requested_path: requested_paths.first().cloned(),
                evaluated_path,
                diagnostics: vec![format!("Lisp render-root reload failed: {error:?}")],
                ..ReloadReport::default()
            };
        }

        if self.sync_theme_to_global {
            self.sync_theme_from_vm();
        }
        self.invalidate_symbol_cache();
        self.flush_widget_trees();
        let _ = self.vm.take_inline_widgets();
        self.vm.set_preserve_state_on_redefinition(false);

        let mut changed_symbols = changed_symbols.into_iter().collect::<Vec<_>>();
        changed_symbols.sort();
        rerendered_roots.sort();
        rerendered_roots.dedup();
        ReloadReport {
            success: true,
            requested_path: requested_paths.first().cloned(),
            evaluated_path,
            changed_symbols,
            rerendered_roots,
            diagnostics: self.vm.source_manager.diagnostics(),
        }
    }

    pub fn lisp_source_paths(&self) -> Vec<PathBuf> {
        self.vm.source_manager.module_graph().known_paths()
    }

    pub fn lisp_source_revision(&self) -> u64 {
        self.vm.source_manager.module_graph().revision()
    }

    pub fn evaluated_source_text(&self, path: &std::path::Path, revision: u64) -> Option<String> {
        self.vm
            .source_manager
            .evaluated_source(path, revision)
            .map(str::to_string)
    }

    #[cfg(test)]
    pub(crate) fn profile_eval_str(
        &mut self,
        src: &str,
    ) -> Result<(Option<Value>, RuntimeEvalProfile), crate::vm::VMError> {
        let mut profile = RuntimeEvalProfile::default();
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.set_current_effect_context(current_buffer_id);
        if src.contains("(effect") || src.contains("(effect-buffer") {
            let clear_started = std::time::Instant::now();
            self.clear_layout_effects();
            profile.clear_layout_effects = clear_started.elapsed();
        }

        let (result, vm_profile) = self.vm.profile_eval_str(src)?;
        profile.vm_parse = vm_profile.parse;
        profile.vm_ast = vm_profile.ast;
        profile.vm_compile = vm_profile.compile;
        profile.vm_execute = vm_profile.execute;

        let sync_started = std::time::Instant::now();
        if self.sync_theme_to_global {
            self.sync_theme_from_vm();
        }
        profile.sync_theme = sync_started.elapsed();

        let cache_started = std::time::Instant::now();
        self.invalidate_symbol_cache();
        profile.invalidate_symbol_cache = cache_started.elapsed();

        let flush_started = std::time::Instant::now();
        self.flush_widget_trees();
        profile.flush_widget_trees = flush_started.elapsed();

        Ok((result, profile))
    }

    // ---- instance records (instance-kinds spec §4/§5) ------------------
    //
    // Thin host-facing wrappers over the VM's instance store. Field writes
    // only dirty readers; the host runs its usual reactive cycle afterwards.

    pub fn instance_kind_schema(&self, kind: &str) -> Option<&crate::vm::InstanceKindSchema> {
        self.vm.instance_kind_schema(kind)
    }

    /// Whether some instance's `:on-tick` wants the next frame. The host
    /// keeps rendering frames while this holds (an animation), and only
    /// then.
    pub fn instance_ticks_active(&self) -> bool {
        self.shared.borrow().instance_ticks.active
    }

    /// Run every awake instance's `:on-tick` once with the seconds since the
    /// previous tick (a nominal 1/60 s after a pause). Returns whether any
    /// hook ran; the host then runs its reactive cycle. A hook returning
    /// nil/false/0 sleeps until `(instance-tick-wake self)`; a hook error
    /// is reported once and sleeps the instance. Writes nothing and bumps
    /// no epoch itself: only the hooks' own `set!`s dirty readers.
    pub fn run_instance_ticks(&mut self, now: Instant) -> bool {
        const NOMINAL_DT: f64 = 1.0 / 60.0;
        let generation = self.vm.instance_kind_schema_generation();
        let cached = self.shared.borrow().instance_ticks.tick_kinds;
        let any_tick_kind = match cached {
            Some((cached_generation, any)) if cached_generation == generation => any,
            _ => {
                let any = self
                    .vm
                    .instance_kind_ids()
                    .iter()
                    .any(|kind| self.vm.instance_kind_schema(kind).is_some_and(|s| s.on_tick.is_some()));
                self.shared.borrow_mut().instance_ticks.tick_kinds = Some((generation, any));
                any
            }
        };
        if !any_tick_kind {
            let mut shared = self.shared.borrow_mut();
            shared.instance_ticks.active = false;
            shared.instance_ticks.last = None;
            return false;
        }
        let mut hooks = Vec::new();
        {
            let shared = self.shared.borrow();
            for id in self.vm.live_instances() {
                if shared.instance_ticks.asleep.contains(&id) {
                    continue;
                }
                let hook = self
                    .vm
                    .instance_kind(id)
                    .and_then(|kind| self.vm.instance_kind_schema(kind))
                    .and_then(|schema| schema.on_tick.clone());
                if let Some(hook) = hook {
                    hooks.push((id, hook));
                }
            }
        }
        let dt = {
            let mut shared = self.shared.borrow_mut();
            let live: HashSet<_> = self.vm.live_instances().into_iter().collect();
            shared.instance_ticks.asleep.retain(|id| live.contains(id));
            let dt = shared
                .instance_ticks
                .last
                .map(|last| now.saturating_duration_since(last).as_secs_f64())
                .filter(|dt| *dt > 0.0 && *dt < 0.25)
                .unwrap_or(NOMINAL_DT);
            shared.instance_ticks.last = (!hooks.is_empty()).then_some(now);
            dt
        };
        let ran = !hooks.is_empty();
        let mut awake = false;
        for (id, hook) in hooks {
            let keep = match self.invoke(hook, vec![Value::Instance(id), Value::Number(dt)]) {
                Ok(result) => !matches!(
                    result,
                    None | Some(Value::Nil) | Some(Value::Bool(false))
                ) && result != Some(Value::Number(0.0)),
                Err(error) => {
                    eprintln!("eseqlisp: :on-tick of instance {id}: {error:?}");
                    false
                }
            };
            if keep {
                awake = true;
            } else {
                self.shared.borrow_mut().instance_ticks.asleep.insert(id);
            }
        }
        let mut shared = self.shared.borrow_mut();
        // A hook may have woken an instance (its own or another's).
        shared.instance_ticks.active = awake
            || self
                .vm
                .live_instances()
                .into_iter()
                .any(|id| {
                    !shared.instance_ticks.asleep.contains(&id)
                        && self
                            .vm
                            .instance_kind(id)
                            .and_then(|kind| self.vm.instance_kind_schema(kind))
                            .is_some_and(|schema| schema.on_tick.is_some())
                });
        if !shared.instance_ticks.active {
            shared.instance_ticks.last = None;
        }
        ran
    }

    // ---- host-bound view buffers (instance-kinds spec §7) ---------------

    /// Bind buffer `target` to `view` (see [`crate::vm::VM::bind_view_buffer`]).
    /// The next reactive cycle renders it; the editor creates the buffer on
    /// the first tree like any named effect target.
    pub fn bind_view_buffer(
        &mut self,
        target: &str,
        view: crate::vm::BoundView,
        key_scope: Option<String>,
    ) {
        self.vm.bind_view_buffer(target, view, key_scope);
    }

    /// Unbind `target` and drop every tree still queued for it.
    pub fn unbind_view_buffer(&mut self, target: &str) -> bool {
        let unbound = self.vm.unbind_view_buffer(target);
        self.drop_queued_trees_for_target(target);
        unbound
    }

    /// Move a binding to a new buffer name (an instance rename).
    pub fn retarget_view_buffer(&mut self, old: &str, new: &str) -> bool {
        let moved = self.vm.retarget_view_buffer(old, new);
        if moved && old != new {
            self.drop_queued_trees_for_target(old);
        }
        moved
    }

    /// Every bound view buffer, sorted by target.
    pub fn bound_view_buffers(&self) -> Vec<(String, crate::vm::BoundView)> {
        self.vm.bound_view_buffers()
    }

    fn drop_queued_trees_for_target(&mut self, target: &str) {
        let target = EffectTarget::BufferName(target.to_string());
        self.shared
            .borrow_mut()
            .pending_buffer_widget_trees
            .retain(|pending| *pending.target() != target);
    }

    /// Every kind id this runtime's VM holds a schema for, sorted.
    pub fn instance_kind_ids(&self) -> Vec<String> {
        self.vm.instance_kind_ids()
    }

    pub fn create_instance(
        &mut self,
        id: crate::vm::InstanceId,
        kind: &str,
    ) -> Result<Value, crate::vm::InstanceError> {
        self.vm.create_instance(id, kind)
    }

    pub fn drop_instance(&mut self, id: crate::vm::InstanceId) -> bool {
        self.vm.drop_instance(id)
    }

    pub fn instance_is_live(&self, id: crate::vm::InstanceId) -> bool {
        self.vm.instance_is_live(id)
    }

    pub fn live_instances(&self) -> Vec<crate::vm::InstanceId> {
        self.vm.live_instances()
    }

    pub fn instance_kind(&self, id: crate::vm::InstanceId) -> Option<&str> {
        self.vm.instance_kind(id)
    }

    pub fn instance_field(
        &self,
        id: crate::vm::InstanceId,
        field: &str,
    ) -> Result<Value, crate::vm::InstanceError> {
        self.vm.instance_field(id, field)
    }

    pub fn set_instance_field(
        &mut self,
        id: crate::vm::InstanceId,
        field: &str,
        value: Value,
    ) -> Result<(), crate::vm::InstanceError> {
        self.vm.set_instance_field(id, field, value)
    }

    pub fn set_instance_builtin_field(
        &mut self,
        id: crate::vm::InstanceId,
        field: crate::vm::InstanceBuiltinField,
        value: Value,
    ) -> Result<(), crate::vm::InstanceError> {
        self.vm.set_instance_builtin_field(id, field, value)
    }

    /// Register the instance of a keyed kind under `key`, or return the one
    /// already there (kind-bindings spec §4, §9); see
    /// [`crate::vm::VM::register_keyed_instance`].
    pub fn register_keyed_instance(
        &mut self,
        kind: &str,
        key: &[u64],
    ) -> Result<crate::vm::InstanceId, crate::vm::InstanceError> {
        self.vm.register_keyed_instance(kind, key)
    }

    /// The live instance of a keyed kind under `key`.
    pub fn keyed_instance(&self, kind: &str, key: &[u64]) -> Option<crate::vm::InstanceId> {
        self.vm.keyed_instance(kind, key)
    }

    /// Drop the instance of a keyed kind under `key` (and its children).
    pub fn drop_keyed_instance(&mut self, kind: &str, key: &[u64]) -> bool {
        self.vm.drop_keyed_instance(kind, key)
    }

    /// Re-key one keyed instance; its id stays.
    pub fn rekey_instance(
        &mut self,
        id: crate::vm::InstanceId,
        key: &[u64],
    ) -> Result<(), crate::vm::InstanceError> {
        self.vm.rekey_instance(id, key)
    }

    /// Re-key several keyed instances at once (a reorder that swaps keys).
    pub fn rekey_instances(
        &mut self,
        moves: &[(crate::vm::InstanceId, crate::vm::InstanceKey)],
    ) -> Result<(), crate::vm::InstanceError> {
        self.vm.rekey_instances(moves)
    }

    /// Whether anything observes `field` of instance `id`: a DAG reader or
    /// a held `#'` binding (kind-bindings spec §9, D3). See
    /// [`crate::vm::VM::host_field_observed`].
    pub fn host_field_observed(&self, id: crate::vm::InstanceId, field: &str) -> bool {
        self.vm.host_field_observed(id, field)
    }

    /// [`Self::host_field_observed`] for several fields at once: bit `i` is
    /// `fields[i]` ([`crate::vm::VM::host_fields_observed`]).
    pub fn host_fields_observed(
        &self,
        id: crate::vm::InstanceId,
        fields: &[&str],
    ) -> crate::vm::ObservedMask {
        self.vm.host_fields_observed(id, fields)
    }

    /// Bumped whenever a kind schema is registered, changed or rolled back
    /// ([`crate::vm::VM::instance_kind_schema_generation`]).
    pub fn instance_kind_schema_generation(&self) -> u64 {
        self.vm.instance_kind_schema_generation()
    }

    /// Bumped whenever an instance field may have gained an observer
    /// ([`crate::vm::VM::instance_observer_epoch`]).
    pub fn instance_observer_epoch(&self) -> u64 {
        self.vm.instance_observer_epoch()
    }

    /// Install the host's answer to reads of unobserved `:host` fields
    /// ([`crate::vm::HostFieldReader`]).
    pub fn set_host_field_reader(&mut self, reader: Option<crate::vm::HostFieldReader>) {
        self.vm.set_host_field_reader(reader);
    }

    /// Reserve kind names for the module that declares them
    /// ([`crate::vm::VM::reserve_kind_names`]).
    pub fn reserve_kind_names(&mut self, module: &str, names: &[&str]) {
        self.vm.reserve_kind_names(module, names);
    }

    /// The one instance of a singleton kind (its kind id).
    pub fn singleton_instance(&self, kind: &str) -> Option<crate::vm::InstanceId> {
        self.vm.singleton_instance(kind)
    }

    /// The current key of a live keyed instance.
    pub fn instance_key(&self, id: crate::vm::InstanceId) -> Option<&[u64]> {
        self.vm.instance_key(id)
    }

    /// The live instance ids of a keyed kind's children under `parent`
    /// (steps of a track), sorted.
    pub fn keyed_children(&self, parent: crate::vm::InstanceId) -> Vec<crate::vm::InstanceId> {
        self.vm.keyed_children(parent)
    }

    /// The live children of `parent` of kind `kind` with their keys,
    /// unordered and without allocating.
    pub fn keyed_children_of_kind<'s>(
        &'s self,
        parent: crate::vm::InstanceId,
        kind: &'s str,
    ) -> impl Iterator<Item = (crate::vm::InstanceId, &'s [u64])> + 's {
        self.vm.keyed_children_of_kind(parent, kind)
    }

    /// [`crate::vm::format_lisp_value`], printing instances of kinds with a
    /// `:key` by kind and key (`<track#41 [3]>`).
    pub fn format_value(&self, value: &Value) -> String {
        self.vm.format_value(value)
    }

    /// Route Lisp `(set! x.label v)` to the host as a queued
    /// `HostCommand::Custom { name: command, payload: {:id :label} }`, so a
    /// rename is the host's (undoable) edit; the host pushes the accepted
    /// label back with [`Self::set_instance_builtin_field`].
    pub fn route_instance_labels_to_host_command(&mut self, command: &str) {
        let shared = self.shared.clone();
        let command = command.to_string();
        self.vm
            .set_instance_label_hook(Some(Rc::new(move |id, label: &Value| {
                let mut payload = HashMap::new();
                payload.insert(
                    "id".to_string(),
                    Rc::new(RefCell::new(Value::Number(id as f64))),
                );
                payload.insert("label".to_string(), Rc::new(RefCell::new(label.clone())));
                shared.borrow_mut().queued_commands.push(HostCommand::Custom {
                    name: command.clone(),
                    payload: Value::Map(payload),
                });
            })));
    }

    pub fn set_global_value(&mut self, name: &str, value: Value) {
        self.vm.set_global_value(name, value);
        if self.sync_theme_to_global && name == "THEME" {
            self.sync_theme_from_vm();
        }
        self.invalidate_symbol_cache();
    }

    pub fn global_value(&self, name: &str) -> Option<Value> {
        self.vm.global_value(name)
    }

    /// Host-side observation of current Lisp state, without execution or a
    /// reactive flush. Unlike a global slot, this resolves the state's value.
    pub fn state_value(&self, name: &str) -> Option<Value> {
        self.vm.state_value(name)
    }

    /// See [`crate::vm::VM::set_step_budget`].
    pub fn set_step_budget(&mut self, budget: Option<u64>) {
        self.vm.set_step_budget(budget);
    }

    pub fn has_global(&self, name: &str) -> bool {
        self.vm.has_global(name)
    }

    /// Resolve a stored handler-name string for dispatch (spec §5): a
    /// handler registered from a declared module was stored qualified
    /// (`module/handler`); if that module never defined it, fall back to
    /// the flat base name (the normal ladder — the handler was a vanilla
    /// global or an editor builtin referenced from the module).
    pub fn resolve_handler_name<'a>(&self, handler: &'a str) -> &'a str {
        if let Some((_, base)) = crate::modules::split_qualified(handler)
            && !self.vm.has_global(handler)
        {
            return base;
        }
        handler
    }

    /// The deprecation warnings this runtime's VM has issued, once each
    /// (`:bindable`, `reactive-value`; eseq-0l17.80).
    pub fn deprecation_warnings(&self) -> &[String] {
        self.vm.deprecation_warnings()
    }

    /// Borrows one field of a reactive namespace without cloning the whole
    /// namespace map. `global_value("SEQ")` clones every key/value pair in the
    /// namespace, so its cost grows with total UI state; prefer this whenever
    /// only a single field is needed.
    pub fn reactive_field_value(&self, namespace: &str, field: &str) -> Option<&Value> {
        self.reactive_registry.field_value(namespace, field)
    }

    pub fn register_reactive(&mut self, name: &str, fields: Vec<(&str, Value)>, writable: bool) {
        let map = self.reactive_registry.register(name, fields, writable);
        // Mark the namespace reactive BEFORE the global write so the
        // by-name ladder pins it to the flat slot; then alias any stale
        // `eseq.vanilla/NAME` slot interned by code compiled earlier.
        self.vm.reactive_namespaces.insert(name.to_string());
        self.vm.set_global_value(name, map);
        self.vm.alias_stale_qualified_slot(name);
        if writable {
            self.vm
                .writable_reactive_namespaces
                .insert(name.to_string());
        } else {
            self.vm.writable_reactive_namespaces.remove(name);
        }
        if self.sync_theme_to_global && name == "THEME" {
            self.sync_theme_from_vm();
        }
        self.invalidate_symbol_cache();
    }

    /// Advance a host-owned reactive source previously injected by a native
    /// and immediately process the targeted dirty effects. Injected sources
    /// live directly in the VM DAG rather than the ordinary reactive registry,
    /// so they do not participate in `run_reactive_cycle` batching.
    pub fn invalidate_reactive_source(
        &mut self,
        namespace: &str,
        field: &str,
        generation: Value,
    ) -> Result<(), crate::vm::VMError> {
        self.vm
            .invalidate_injected_reactive_source(namespace, field, generation);
        self.vm.process_dirty_reactive()?;
        self.flush_vm_reactive_sets();
        if self.sync_theme_to_global {
            self.sync_theme_from_vm();
        }
        self.flush_widget_trees();
        Ok(())
    }

    /// Queue fresh generations for every subscribed host-owned field in a
    /// namespace. The invalidations join the next ordinary reactive cycle, so
    /// effects observe all reactive registry writes from that cycle before
    /// they re-render. Repeated calls before the cycle retain only the newest
    /// generation for each field.
    pub fn queue_reactive_namespace_invalidation(
        &mut self,
        namespace: &str,
        mut generation_for_field: impl FnMut(&str) -> Value,
    ) {
        for field in self.vm.subscribed_injected_reactive_fields(namespace) {
            let generation = generation_for_field(&field);
            self.pending_injected_reactive_invalidations.insert(
                ReactiveFieldKey::new(namespace, field),
                generation,
            );
        }
    }

    /// Update one reactive field.
    ///
    /// `#[track_caller]` makes filtered UI traces identify the host write site,
    /// rather than only the field and value. This is especially useful for
    /// shared status/error fields that have many independent producers.
    #[track_caller]
    pub fn set_reactive(
        &mut self,
        namespace: &str,
        field: &str,
        value: Value,
    ) -> ReactiveSetResult {
        // Fast path: unchanged writes skip the subscriber lookup and clones
        // below. Hot sync paths issue thousands of no-op sets per frame.
        if !trace_ui_enabled()
            && self
                .reactive_registry
                .is_unchanged(namespace, field, &value)
        {
            return ReactiveSetResult {
                changed: false,
                effects_dirty: false,
                widgets_dirty: false,
            };
        }
        let trace = trace_ui_field_enabled(namespace, field);
        let previous = if trace {
            self.vm.global_value(namespace).and_then(|namespace_value| {
                let Value::Map(map) = namespace_value else {
                    return None;
                };
                map.get(field).map(|value| value.borrow().clone())
            })
        } else {
            None
        };
        let next_for_trace = trace.then(|| value.clone());
        let enqueue_effect_dirty = self.vm.has_reactive_subscribers(namespace, field);
        let value_for_vm = value.clone();
        let outcome = self
            .reactive_registry
            .set(namespace, field, value, enqueue_effect_dirty);
        if outcome.changed || !outcome.registered {
            self.vm
                .update_reactive_global(namespace, field, value_for_vm);
            if !enqueue_effect_dirty {
                self.vm.sync_unobserved_reactive_source(namespace, field);
            }
        }
        let widget_ids = outcome.widget_ids;
        let widgets_dirty = !widget_ids.is_empty();
        if trace {
            let caller = std::panic::Location::caller();
            let preview_widgets = widget_ids
                .iter()
                .take(12)
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let widget_suffix = if widget_ids.len() > 12 { ",..." } else { "" };
            eprintln!(
                "[ui-trace][set-reactive] {namespace}.{field} caller={}:{}:{} prev={} next={} subscribers={} effect_dirty={} widgets_dirty={} widget_ids=[{}{}] widget_count={}",
                caller.file(),
                caller.line(),
                caller.column(),
                summarize_reactive_value(previous.as_ref()),
                summarize_reactive_value(next_for_trace.as_ref()),
                enqueue_effect_dirty,
                outcome.effect_dirty,
                widgets_dirty,
                preview_widgets,
                widget_suffix,
                widget_ids.len(),
            );
        }
        self.mark_widgets_dirty(widget_ids);
        // Reactive bindings dirtied specific widgets, but they do not mutate
        // widget-local state such as hover, scroll, focus, or animation state.
        // Keep the global widget primitive cache generation stable so high-rate
        // bindings do not invalidate unrelated static widget primitives.
        if self.sync_theme_to_global && namespace == "THEME" {
            self.sync_theme_from_registry();
        }
        ReactiveSetResult {
            changed: outcome.changed || !outcome.registered,
            effects_dirty: outcome.effect_dirty,
            widgets_dirty,
        }
    }

    /// Value-patch variant of set_reactive (docs/fx-value-delta-spec.md).
    /// When the candidate differs from the stored value only at Number/Bool
    /// leaves inside an identically-shaped container tree, the differing
    /// leaves are written into the stored tree's shared cells and NO
    /// subscribers are dirtied — later Lisp evals read the fresh values, and
    /// live display flows through the per-param field bindings synced
    /// alongside. Any shape/string/variant difference (device added, slot
    /// count, rename, track switch) falls back to the full set_reactive
    /// pipeline, so this is safe wherever set_reactive is.
    #[track_caller]
    pub fn set_reactive_value_patch(
        &mut self,
        namespace: &str,
        field: &str,
        value: Value,
    ) -> ReactiveSetResult {
        match self
            .reactive_registry
            .classify_value_patch(namespace, field, &value)
        {
            Some(crate::reactive::ReactiveValueDelta::Equal) => ReactiveSetResult {
                changed: false,
                effects_dirty: false,
                widgets_dirty: false,
            },
            Some(crate::reactive::ReactiveValueDelta::Patchable) => {
                let patched = self
                    .reactive_registry
                    .apply_value_patch(namespace, field, &value);
                static SCENE_TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *SCENE_TRACE
                    .get_or_init(|| std::env::var("ESEQ_SCENE_TRACE").is_ok_and(|v| v == "1"))
                    || trace_ui_enabled()
                {
                    eprintln!("[reactive-value-patch] {namespace}.{field} leaves={patched}");
                }
                ReactiveSetResult {
                    changed: false,
                    effects_dirty: false,
                    widgets_dirty: false,
                }
            }
            Some(crate::reactive::ReactiveValueDelta::Structural) | None => {
                self.set_reactive(namespace, field, value)
            }
        }
    }

    pub fn set_reactive_list_index(
        &mut self,
        namespace: &str,
        field: &str,
        index: usize,
        value: Value,
    ) -> ReactiveSetResult {
        let enqueue_effect_dirty = self.vm.has_reactive_subscribers(namespace, field);
        let value_for_vm = value.clone();
        let outcome = self.reactive_registry.set_list_index(
            namespace,
            field,
            index,
            value,
            enqueue_effect_dirty,
        );
        if outcome.changed || !outcome.registered {
            self.vm
                .update_reactive_global_list_index(namespace, field, index, value_for_vm);
            if !enqueue_effect_dirty {
                self.vm.sync_unobserved_reactive_source(namespace, field);
            }
        }
        let widget_ids = outcome.widget_ids;
        let widgets_dirty = !widget_ids.is_empty();
        self.mark_widgets_dirty(widget_ids);
        ReactiveSetResult {
            changed: outcome.changed || !outcome.registered,
            effects_dirty: outcome.effect_dirty,
            widgets_dirty,
        }
    }

    pub fn set_layout_viewport(&mut self, cols: u16, rows: u16) {
        self.set_layout_viewport_exact(cols as f32, rows as f32);
    }

    pub fn set_layout_viewport_exact(&mut self, cols: f32, rows: f32) {
        self.set_layout_viewport_exact_inner(cols, rows, true);
    }

    /// `set_layout_viewport_exact` that leaves a pending deferred layout
    /// invalidation pending instead of settling it.
    ///
    /// Input routing sets the layout viewport to the tile it is about to
    /// dispatch into, and it does that once per *raw* event. Settling there
    /// turns a coalesced scroll burst back into one full relayout per event —
    /// precisely what `invalidate_layout_deferred` exists to avoid — while the
    /// layout it would rebuild is thrown away again by the next event in the
    /// same burst. Render paths still settle; they are the ones that need the
    /// new geometry.
    pub fn set_layout_viewport_exact_deferring(&mut self, cols: f32, rows: f32) {
        self.set_layout_viewport_exact_inner(cols, rows, false);
    }

    fn set_layout_viewport_exact_inner(&mut self, cols: f32, rows: f32, settle_deferred: bool) {
        let cols = cols.max(1.0);
        let rows = rows.max(1.0);
        if self.layout_cols.to_bits() == cols.to_bits()
            && self.layout_rows.to_bits() == rows.to_bits()
        {
            if settle_deferred {
                self.flush_deferred_layout_invalidation();
            }
            if self.current_layout.is_none() && self.current_widget_tree.is_some() {
                self.relayout_current_tree_because("viewport-settle");
            }
            return;
        }
        self.layout_cols = cols;
        self.layout_rows = rows;
        // Viewport changes invalidate layout geometry even if the widget tree is unchanged.
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.deferred_layout_invalidated = false;
        self.relayout_current_tree_because("viewport-resize");
    }

    /// Set the whole-window viewport in the current tile's local cell
    /// coordinates (see `LayoutEngine::frame_viewport`). Invalidates the
    /// current layout lazily on change — the next viewport/relayout call
    /// rebuilds it — so callers can set this before `set_layout_viewport_exact`
    /// without triggering a double layout.
    pub fn set_layout_frame_viewport(&mut self, frame_viewport: Option<crate::layout::Rect>) {
        if self.layout_frame_viewport == frame_viewport {
            return;
        }
        self.layout_frame_viewport = frame_viewport;
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.force_layout_revision_bump = true;
    }

    pub fn layout_frame_viewport(&self) -> Option<crate::layout::Rect> {
        self.layout_frame_viewport
    }

    /// Set the tile's content-scroll offsets `(cols, rows)` for subsequent
    /// layout passes (see `LayoutEngine::content_scroll`).
    ///
    /// Deliberately does NOT invalidate the layout: panning a tile would then
    /// rebuild the whole widget layout every frame. Only frame-anchored
    /// widgets read it, and scroll is trapped while one of those is open, so
    /// the next relayout picks up the current value.
    pub fn set_layout_content_scroll(&mut self, content_scroll: (f32, f32)) {
        self.layout_content_scroll = content_scroll;
    }

    /// Force a full relayout on the next render pass.
    /// Used when internal widget state (e.g. tree expand/collapse) changes
    /// the widget's size without changing the widget tree data.
    pub fn invalidate_layout(&mut self) {
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.force_layout_revision_bump = true;
        self.relayout_current_tree_because("invalidate-layout");
    }

    /// Coalesce state-driven relayout work until the next frame build.
    ///
    /// Scroll gestures can arrive in dense bursts. Virtualized layouts need the
    /// latest scroll state to choose their materialized child window, but doing
    /// a full layout on every raw scroll event would make the burst itself
    /// expensive. This keeps the previous layout around for hit testing while
    /// marking one full relayout for the next render pass.
    pub fn invalidate_layout_deferred(&mut self) {
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.force_layout_revision_bump = true;
        self.deferred_layout_invalidated = true;
    }

    pub fn flush_deferred_layout_invalidation(&mut self) {
        if !self.deferred_layout_invalidated {
            return;
        }
        self.deferred_layout_invalidated = false;
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.relayout_current_tree_because("deferred-invalidation");
    }

    pub fn layout_aspect(&self) -> f32 {
        self.layout_aspect
    }

    pub fn layout_cell_dims(&self) -> (f32, f32) {
        (self.layout_cell_w, self.layout_cell_h)
    }

    pub fn set_layout_cell_dimensions(&mut self, cell_w: f32, cell_h: f32) {
        if !cell_w.is_finite() || !cell_h.is_finite() || cell_w <= 0.0 || cell_h <= 0.0 {
            return;
        }
        if (self.layout_cell_w - cell_w).abs() < f32::EPSILON
            && (self.layout_cell_h - cell_h).abs() < f32::EPSILON
        {
            return;
        }
        self.layout_cell_w = cell_w;
        self.layout_cell_h = cell_h;
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.relayout_current_tree_because("cell-dimensions");
    }

    /// Set the text measurer for proportional font layout (Metal backend).
    /// Also stores cell dimensions for pixel↔cell conversion.
    pub fn set_text_measurer(&mut self, measurer: Box<dyn TextMeasurer>, cell_w: f32, cell_h: f32) {
        let measurer: Rc<dyn TextMeasurer> = Rc::from(measurer);
        // Render-pass code (e.g. text-input caret metrics) needs a measurer to
        // recover from measure-pass cache misses under subtree layout reuse.
        crate::widget_render::set_render_text_measurer(Rc::clone(&measurer));
        self.text_measurer = Some(measurer);
        self.layout_cell_w = cell_w;
        self.layout_cell_h = cell_h;
        // Force relayout with the new measurer.
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.relayout_current_tree_because("text-measurer");
    }

    pub fn set_widget_id_offset(&mut self, offset: u64) {
        if self.widget_id_offset == offset {
            return;
        }
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.widget_id_offset = offset;
        self.current_layout = None;
        self.relayout_current_tree_because("widget-id-offset");
    }

    pub fn set_layout_aspect(&mut self, aspect: f32) {
        if (self.layout_aspect - aspect).abs() < f32::EPSILON {
            return;
        }
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.layout_aspect = aspect;
        self.current_layout = None;
        self.relayout_current_tree_because("layout-aspect");
    }

    pub fn invoke(
        &mut self,
        callable: Value,
        args: Vec<Value>,
    ) -> Result<Option<Value>, crate::vm::VMError> {
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.set_current_effect_context(current_buffer_id);
        // `ESEQLISP_PROFILE_UI`: report invokes slower than 2ms, split into
        // the VM call and the flushes that follow it (no clock reads when off).
        let started = self.perf_stats.enabled.then(Instant::now);
        let lap = || started.map(|s| s.elapsed()).unwrap_or_default();
        let result = self.vm.invoke(callable, args);
        let vm_done = lap();
        let mut splits = [std::time::Duration::ZERO; 3];
        if result.is_ok() {
            self.flush_vm_reactive_sets();
            splits[0] = lap();
            if self.sync_theme_to_global {
                self.sync_theme_from_vm();
            }
            splits[1] = lap();
            self.flush_widget_trees();
            splits[2] = lap();
        }
        if let Some(started) = started.filter(|s| s.elapsed() >= std::time::Duration::from_millis(2)) {
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
            // The effects the VM's post-call process_dirty_reactive ran
            // (kind writes made before the call dirty them).
            let mut effects = self.vm.take_reactive_exec_timings();
            let effects_total: std::time::Duration = effects.iter().map(|t| t.elapsed).sum();
            effects.sort_by(|a, b| b.elapsed.cmp(&a.elapsed));
            let top = effects
                .iter()
                .take(5)
                .map(|t| format!("{}:{:.2}ms", t.label, ms(t.elapsed)))
                .collect::<Vec<_>>()
                .join(",");
            eprintln!(
                "[ui-profile][slow-invoke] total={:.2}ms vm={:.2}ms (effects n={} {:.2}ms) reactive-sets={:.2}ms theme={:.2}ms widget-trees={:.2}ms top=[{top}]",
                ms(started.elapsed()),
                ms(vm_done),
                effects.len(),
                ms(effects_total),
                ms(splits[0].saturating_sub(vm_done)),
                ms(splits[1].saturating_sub(splits[0])),
                ms(splits[2].saturating_sub(splits[1])),
            );
        }
        result
    }

    pub fn invoke_global(
        &mut self,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Option<Value>, crate::vm::VMError> {
        let callable = self
            .vm
            .global_value(name)
            .ok_or_else(|| crate::vm::VMError::UnknownVariable(name.to_string()))?;
        self.invoke(callable, args)
    }

    /// Install the editor's authoritative set of named buffers that hold a
    /// committed widget tree but are not presented by any tile. Effects
    /// targeting them stay dirty in the VM; `run_reactive_cycle` resumes them
    /// as soon as their target leaves this set.
    pub fn set_hidden_effect_buffer_names(&mut self, names: HashSet<String>) {
        self.vm.set_hidden_effect_buffer_names(names);
    }

    pub fn has_dirty_effect_for_buffer(&self, buffer_name: &str) -> bool {
        self.vm.has_dirty_effect_for_buffer(buffer_name)
    }

    pub fn flush_hidden_effect_buffer(&mut self, buffer_name: &str) -> Result<(), String> {
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.set_current_effect_context(current_buffer_id);
        let result = self
            .vm
            .flush_hidden_effect_buffer(buffer_name)
            .map_err(|err| format!("{err:?}"));
        if result.is_ok() {
            let _ = self.flush_widget_trees();
        }
        result
    }

    /// True when a dirty effect on a visible target waits for a reactive
    /// cycle: one deferred while its buffer was hidden that is visible again,
    /// or one dirtied outside the reactive registry (a kind field write).
    /// Effects whose last run failed are not pending: they wait for an input
    /// change.
    pub fn has_pending_visible_effect_work(&self) -> bool {
        self.vm.has_visible_deferred_effects()
    }

    pub fn run_reactive_cycle(&mut self) {
        let total_started = Instant::now();
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.set_current_effect_context(current_buffer_id);
        let dirty = self.reactive_registry.drain_dirty();
        let injected = std::mem::take(&mut self.pending_injected_reactive_invalidations);
        // Deferred effects for hidden buffers stay in the DAG's dirty set
        // indefinitely, so `process_dirty_reactive` would pay a full
        // `topo_sort_dirty` every idle cycle to produce no work. Skip that
        // unless a dirty effect targets something visible: a deferred effect
        // whose buffer became visible, or one a kind field write dirtied
        // outside the registry. Those are the only other reasons an
        // empty-dirty cycle has anything to do.
        if dirty.is_empty() && injected.is_empty() && !self.vm.has_visible_deferred_effects() {
            if trace_ui_enabled() {
                eprintln!("[ui-trace][reactive-cycle] dirty=[] no-op");
            }
            return;
        }

        let dirty_len = dirty.len() + injected.len();
        let mut dirty_fields = dirty
            .iter()
            .map(|(namespace, field, _)| format!("{namespace}.{field}"))
            .collect::<Vec<_>>();
        dirty_fields.extend(
            injected
                .keys()
                .map(|field| format!("{}.{}", field.namespace, field.field)),
        );
        for (field, generation) in injected {
            self.vm.invalidate_injected_reactive_source(
                &field.namespace,
                &field.field,
                generation,
            );
        }
        let apply_started = Instant::now();
        let apply_result = if dirty.is_empty() {
            self.vm.process_visible_dirty_effects()
        } else {
            self.vm.apply_reactive_changes(dirty)
        };
        match apply_result {
            Ok(()) => {
                let apply_elapsed = apply_started.elapsed();
                let exec_timings = self.vm.take_reactive_exec_timings();
                let function_profiles = self.vm.take_reactive_function_profiles();
                if dirty_len == 0 && exec_timings.is_empty() {
                    if trace_ui_enabled() {
                        eprintln!("[ui-trace][reactive-cycle] dirty=[] no-op");
                    }
                    return;
                }
                self.flush_vm_reactive_sets();
                if self.sync_theme_to_global {
                    self.sync_theme_from_vm();
                }
                self.last_ui_invalidation_trace = Some(UiInvalidationTrace {
                    dirty_fields,
                    reactive_apply_duration: apply_elapsed,
                    reactive_exec_timings: exec_timings
                        .iter()
                        .map(|timing| (timing.profile_label(), timing.elapsed))
                        .collect(),
                    reactive_function_profiles: function_profiles,
                    ..UiInvalidationTrace::default()
                });
                let flush_started = Instant::now();
                let flush_stats = self.flush_widget_trees();
                let flush_elapsed = flush_started.elapsed();
                if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                    trace.affected_buffers = flush_stats.affected_buffers.clone();
                    trace.active_buffer_targets = flush_stats.active_buffer_targets;
                    trace.inactive_buffer_targets = flush_stats.inactive_buffer_targets;
                    trace.widget_tree_flushes = flush_stats.widget_tree_flushes;
                    trace.pending_widget_tree_count = flush_stats.pending_widget_tree_count;
                    trace.full_buffer_reruns = flush_stats.full_buffer_reruns;
                    trace.subtree_reruns = flush_stats.subtree_reruns;
                    trace.reevaluated_subtree_roots = flush_stats.reevaluated_subtree_roots;
                    trace.pending_subtree_patch_count = flush_stats.pending_subtree_patch_count;
                    trace.reactive_flush_duration = flush_elapsed;
                    trace.reactive_cycle_duration = total_started.elapsed();
                }
                if std::env::var_os("ESEQLISP_TRACE_UI").is_some()
                    && let Some(trace) = self.last_ui_invalidation_trace.as_ref()
                {
                    eprintln!("{}", format_ui_invalidation_trace(trace, &exec_timings));
                }
                self.perf_stats.note_reactive_cycle(
                    dirty_len,
                    apply_elapsed,
                    flush_elapsed,
                    total_started.elapsed(),
                    exec_timings,
                    &flush_stats,
                );
            }
            Err(error) => {
                if std::env::var_os("ESEQLISP_TRACE_UI").is_some() {
                    let context = self
                        .vm
                        .take_last_reactive_error_context()
                        .unwrap_or_else(|| "<unknown>".to_string());
                    let detail = self
                        .vm
                        .take_last_reactive_error_detail()
                        .unwrap_or_else(|| "-".to_string());
                    let dirty_label = dirty_fields.join(",");
                    eprintln!(
                        "[ui-trace] reactive-cycle-error dirty=[{dirty_label}] context={context} error={error:?} detail={detail}"
                    );
                }
            }
        }
    }

    /// The views and effects that threw since the last call (see
    /// [`crate::vm::VM::take_reactive_failures`]): how a host says why a
    /// buffer did not draw.
    pub fn take_reactive_errors(&mut self) -> Vec<String> {
        self.vm.take_reactive_failures()
    }

    fn flush_vm_reactive_sets(&mut self) {
        for (namespace, field, value) in self.vm.take_pending_reactive_sets() {
            let outcome = self.reactive_registry.set(&namespace, &field, value, false);
            self.mark_widgets_dirty(outcome.widget_ids);
        }
        self.flush_binding_repaints();
    }

    /// Instance field bindings (`#'x.field`): the VM already wrote the slots,
    /// so only the bound widgets repaint. Flushed lazily, wherever the dirty
    /// widget ids are read, so every VM entry point (Lisp `set!`, host
    /// `set_instance_field`, `drop_instance`) is covered without its own flush.
    fn flush_binding_repaints(&mut self) {
        for (namespace, field) in self.vm.take_pending_binding_repaints() {
            let widget_ids: Vec<u64> = self
                .reactive_registry
                .bound_widget_ids(&namespace, &field)
                .collect();
            self.mark_widgets_dirty(widget_ids);
        }
    }

    fn mark_widgets_dirty(&mut self, ids: impl IntoIterator<Item = u64>) {
        for widget_id in ids {
            if !self.dirty_widget_ids.contains(&widget_id) {
                self.dirty_widget_ids.push(widget_id);
            }
        }
    }

    fn sync_theme(&mut self, value: Option<Value>) {
        if let Some(v) = value {
            crate::theme::sync_from_value(&v);
        }
    }

    fn sync_theme_from_vm(&mut self) {
        let value = self.vm.global_value("THEME");
        self.sync_theme(value);
    }

    fn sync_theme_from_registry(&mut self) {
        let value = self.reactive_registry.namespace_value("THEME");
        self.sync_theme(value);
    }

    pub fn global_names(&self) -> &[String] {
        self.vm.global_names()
    }

    /// Demand for host display data, including authored UI and nonvisual
    /// observers. The editor maintains bindings for all visible tile layouts.
    pub fn has_live_reactive_consumers(&self, namespace: &str, field: &str) -> bool {
        self.reactive_registry.has_widget_readers(namespace, field)
            || self.vm.has_live_reactive_consumers(namespace, field)
    }

    /// The definition header of a Lisp function, by qualified or display
    /// name (docs/command-palette-spec.md §3).
    pub fn definition_header(&self, name: &str) -> Option<&crate::lang::def_header::DefinitionHeader> {
        let headers = &self.vm.definition_headers;
        headers.get(name).or_else(|| headers.get(&crate::modules::qualify(crate::modules::IMPLICIT_MODULE, name)))
    }

    /// Every `:command` definition, by display name, in definition order —
    /// the order its source lists them, which the palette keeps within a
    /// section (docs/command-palette-spec.md §4).
    pub fn commands(&self) -> Vec<(String, &crate::lang::def_header::DefinitionHeader)> {
        let mut commands: Vec<(usize, &String, &crate::lang::def_header::DefinitionHeader)> = self
            .vm
            .definition_headers
            .iter()
            .filter(|(_, header)| header.command.is_some())
            .map(|(global, header)| (usize::MAX, global, header))
            .collect();
        let wanted: HashSet<&str> = commands.iter().map(|(_, global, _)| global.as_str()).collect();
        let order: HashMap<&str, usize> = self
            .vm
            .global_names()
            .iter()
            .enumerate()
            .filter(|(_, name)| wanted.contains(name.as_str()))
            .map(|(idx, name)| (name.as_str(), idx))
            .collect();
        for command in &mut commands {
            command.0 = order.get(command.1.as_str()).copied().unwrap_or(usize::MAX);
        }
        commands.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        commands
            .into_iter()
            .map(|(_, global, header)| (crate::modules::strip_implicit(global).to_string(), header))
            .collect()
    }

    /// Registered palette groups, in registration order.
    pub fn command_groups(&self) -> Vec<CommandGroup> {
        self.shared.borrow().command_groups.clone()
    }

    /// Display names of every global holding a callable (a function, native
    /// or override dispatcher): what M-x can actually run.
    pub fn callable_global_names(&self) -> Vec<String> {
        self.vm
            .callable_global_names()
            .map(|name| crate::modules::strip_implicit(name).to_string())
            .collect()
    }

    /// The value a command header's `:choices` / `:current` symbol names,
    /// resolved in `command`'s module (then globally): a function is called
    /// with no arguments, any other global is read as is.
    fn header_symbol_value(&mut self, command: &str, symbol: &str) -> Result<Value, String> {
        let name = self.header_symbol_global(command, symbol);
        match self.vm.global_value(&name) {
            Some(value) if crate::lang::vm::is_callable(&value) => self
                .invoke_global(&name, Vec::new())
                .map(|value| value.unwrap_or(Value::Nil))
                .map_err(|error| format!("{symbol}: {error:?}")),
            Some(value) => Ok(value),
            None => Err(format!("{command}: no function or global named `{symbol}`")),
        }
    }

    /// The choices for `command`'s next argument after `picked`, as palette
    /// entries (spec §3.2): each item is a plain value, or a dict with
    /// `:label`, `:value` and optional `:detail`. The step's source function
    /// is called with `picked`.
    pub fn command_choices(&mut self, command: &str, picked: &[Value]) -> Result<Vec<CommandChoice>, String> {
        let Some(source) = self.command_choice_sources(command)?.into_iter().nth(picked.len()) else {
            return Ok(Vec::new());
        };
        self.choices_from_source(command, &source, picked)
    }

    /// Each `:choices` step's source, resolved once: the function to call
    /// with the picks so far, or the global's value. A walk over every
    /// choice (palette search) resolves these once rather than per call.
    pub fn command_choice_sources(&mut self, command: &str) -> Result<Vec<Value>, String> {
        let symbols: Vec<String> = self
            .definition_header(command)
            .map(|header| header.choices.iter().map(|step| step.source.clone()).collect())
            .unwrap_or_default();
        symbols
            .into_iter()
            .map(|symbol| {
                let name = self.header_symbol_global(command, &symbol);
                self.vm.global_value(&name).ok_or_else(|| format!("{command}: no function or global named `{symbol}`"))
            })
            .collect()
    }

    /// The choices a resolved `source` (see [`Self::command_choice_sources`])
    /// gives after `picked`.
    pub fn choices_from_source(
        &mut self,
        command: &str,
        source: &Value,
        picked: &[Value],
    ) -> Result<Vec<CommandChoice>, String> {
        // A choice source is a query: call the VM directly, without the UI
        // flush (theme sync, widget trees) a command's invocation pays —
        // palette search calls one source per instrument.
        let list = if crate::lang::vm::is_callable(source) {
            self.vm
                .invoke(source.clone(), picked.to_vec())
                .map_err(|error| format!("{command}: :choices failed: {error:?}"))?
                .unwrap_or(Value::Nil)
        } else {
            source.clone()
        };
        let Value::List(items) = list else {
            return Err(format!("{command}: :choices did not return a list"));
        };
        Ok(items
            .iter()
            .map(|item| {
                let item = item.borrow();
                let field = |key: &str| match &*item {
                    Value::Map(map) => map.get(key).map(|value| value.borrow().clone()),
                    _ => None,
                };
                let value = field("value").unwrap_or_else(|| item.clone());
                let label = match field("label").unwrap_or_else(|| value.clone()) {
                    Value::String(text) => text,
                    other => self.format_value(&other),
                };
                let detail = match field("detail") {
                    Some(Value::String(text)) => Some(text),
                    Some(Value::Nil) | None => None,
                    Some(other) => Some(self.format_value(&other)),
                };
                let search = field("search");
                let searchable = !matches!(search, Some(Value::Bool(false)));
                let stands_for_parent = matches!(&search, Some(Value::Keyword(key)) if key == "parent");
                let glyph = match field("glyph") {
                    Some(Value::String(key)) if !key.is_empty() => Some(key),
                    _ => None,
                };
                let icon = match field("icon") {
                    Some(Value::Keyword(name)) | Some(Value::String(name)) if !name.is_empty() => {
                        Some(name)
                    }
                    _ => None,
                };
                let checked = matches!(field("checked"), Some(Value::Bool(true)));
                CommandChoice { label, value, detail, searchable, stands_for_parent, glyph, icon, checked }
            })
            .collect())
    }

    /// The global a header symbol names: `symbol` in `command`'s module when
    /// it is defined there, else as written.
    fn header_symbol_global(&self, command: &str, symbol: &str) -> String {
        crate::modules::split_qualified(command)
            .map(|(module, _)| crate::modules::qualify(module, symbol))
            .filter(|name| self.vm.has_global(name))
            .unwrap_or_else(|| symbol.to_string())
    }

    /// Calls `command`'s `:preview` with `value` (the command itself for
    /// `:preview true`). Returns false when it has none.
    pub fn command_preview(&mut self, command: &str, value: Value) -> Result<bool, String> {
        let Some(symbol) = self.definition_header(command).and_then(|header| header.preview.clone()) else {
            return Ok(false);
        };
        let name = if symbol == "true" { command.to_string() } else { self.header_symbol_global(command, &symbol) };
        self.invoke_global(&name, vec![value]).map(|_| true).map_err(|error| format!("{symbol}: {error:?}"))
    }

    /// Calls `command`'s `:revert` (no arguments). Returns false when it
    /// has none.
    pub fn command_revert(&mut self, command: &str) -> Result<bool, String> {
        let Some(symbol) = self.definition_header(command).and_then(|header| header.revert.clone()) else {
            return Ok(false);
        };
        let name = self.header_symbol_global(command, &symbol);
        self.invoke_global(&name, vec![]).map(|_| true).map_err(|error| format!("{symbol}: {error:?}"))
    }

    /// A command's `:current` value, if it declares one and it resolves.
    pub fn command_current(&mut self, command: &str) -> Option<Value> {
        let symbol = self.definition_header(command)?.current.clone()?;
        self.header_symbol_value(command, &symbol).ok()
    }

    pub fn symbol_metadata(&self) -> &HashMap<String, SymbolMetadata> {
        &self.symbol_metadata
    }

    pub fn completion_symbols(&mut self) -> Rc<Vec<String>> {
        if let Some(symbols) = &self.cached_completion_symbols {
            return symbols.clone();
        }

        // Completions show bare names: `eseq.vanilla/foo` inserts and
        // resolves as `foo` (module-system spec slice 0).
        let mut symbols = self
            .vm
            .global_names()
            .iter()
            .map(|name| crate::modules::strip_implicit(name).to_string())
            .collect::<Vec<_>>();
        symbols.extend(
            self.symbol_metadata
                .keys()
                .map(|name| crate::modules::strip_implicit(name).to_string()),
        );
        // Macros are compile-time declarations, not VM globals. Discover them
        // from the live registry so library and user macros share this path.
        symbols.extend(
            self.vm.macros.keys()
                .map(|name| crate::modules::strip_implicit(name).to_string()),
        );
        for global in self.vm.global_names() {
            if let Some(Value::Map(map)) = self.vm.global_value(global) {
                let display = crate::modules::strip_implicit(global);
                let mut keys = map.keys().cloned().collect::<Vec<_>>();
                keys.sort();
                symbols.extend(keys.into_iter().map(|key| format!("{display}.{key}")));
            }
        }
        symbols.retain(|symbol| !self.removed_names.contains(symbol));
        symbols.sort();
        symbols.dedup();
        let symbols = Rc::new(symbols);
        self.cached_completion_symbols = Some(Rc::clone(&symbols));
        symbols
    }

    pub fn module_completions(&mut self) -> Vec<String> {
        if let Some(modules) = &self.cached_module_completions {
            return modules.clone();
        }

        let modules = discover_module_completions(&self.module_completion_roots);
        self.cached_module_completions = Some(modules.clone());
        modules
    }

    /// One symbol's completion metadata, without cloning the whole map.
    pub fn completion_metadata_for(&mut self, name: &str) -> Option<SymbolMetadata> {
        if self.cached_completion_metadata.is_none() {
            self.completion_metadata();
        }
        self.cached_completion_metadata.as_ref()?.get(name).cloned()
    }

    /// Whether `name` carries documentation: a `:doc` slot, a docstring,
    /// the comment above its definition, or a native's registered docs.
    pub fn is_documented(&mut self, name: &str) -> bool {
        if self.cached_completion_metadata.is_none() {
            self.completion_metadata();
        }
        self.cached_completion_metadata
            .as_ref()
            .and_then(|metadata| metadata.get(name))
            .is_some_and(|metadata| !metadata.docs.trim().is_empty())
    }

    pub fn completion_metadata(&mut self) -> HashMap<String, SymbolMetadata> {
        if let Some(metadata) = &self.cached_completion_metadata {
            return metadata.clone();
        }

        let mut metadata = self.symbol_metadata.clone();
        // A definition documented by its source (a `:doc` slot, docstring or
        // the comment above it), latest load first among those; a native's
        // registered docs and a `:doc` header (below) win over it.
        let mut documented: HashMap<String, SymbolMetadata> = HashMap::new();
        for (global, signature, docs) in self.vm.comment_docs() {
            documented.insert(
                crate::modules::strip_implicit(&global).to_string(),
                SymbolMetadata { signature, docs, keyword_args: Vec::new() },
            );
        }
        for (name, meta) in documented {
            metadata.entry(name).or_insert(meta);
        }
        // A documented Lisp `def` is the live definition, so its header wins
        // over a native it shadows.
        for (global, header) in &self.vm.definition_headers {
            let Some(docs) = header.doc.clone() else { continue };
            metadata.insert(
                crate::modules::strip_implicit(global).to_string(),
                SymbolMetadata { signature: header.signature.clone(), docs, keyword_args: Vec::new() },
            );
        }
        for (name, definition) in self.vm.macros.iter() {
            let display = crate::modules::strip_implicit(name);
            metadata.entry(display.to_string()).or_insert_with(|| {
                let mut signature = format!("({display}");
                for param in &definition.params {
                    signature.push(' ');
                    signature.push_str(param);
                }
                if let Some(rest) = &definition.rest_param {
                    signature.push_str(" &rest ");
                    signature.push_str(rest);
                }
                signature.push(')');
                SymbolMetadata {
                    signature,
                    docs: "Lisp macro; arguments are expanded before evaluation.".to_string(),
                    keyword_args: Vec::new(),
                }
            });
        }
        for global in self.vm.global_names() {
            if let Some(Value::Map(map)) = self.vm.global_value(global) {
                let display = crate::modules::strip_implicit(global);
                let mut keys = map.keys().cloned().collect::<Vec<_>>();
                keys.sort();
                for key in keys {
                    let label = format!("{display}.{key}");
                    metadata.entry(label).or_insert_with(|| SymbolMetadata {
                        signature: format!("{display}.{key}"),
                        docs: format!("Field '{key}' on runtime map '{display}'."),
                        keyword_args: Vec::new(),
                    });
                }
            }
        }
        self.cached_completion_metadata = Some(metadata.clone());
        metadata
    }

    pub fn symbol_revision(&self) -> u64 {
        self.symbol_revision
    }

    pub fn take_status_message(&mut self) -> Option<String> {
        self.shared.borrow_mut().status_message.take()
    }

    pub fn enqueue_host_command(&mut self, command: HostCommand) {
        self.shared.borrow_mut().queued_commands.push(command);
    }

    pub fn layout_revision(&self) -> u64 {
        self.layout_revision
    }

    pub fn take_dirty_widget_ids(&mut self) -> Vec<u64> {
        self.flush_binding_repaints();
        std::mem::take(&mut self.dirty_widget_ids)
    }

    fn replace_dirty_widget_ids_for_layout(
        &mut self,
        previous_layout: Option<&LayoutNode>,
        replacement: impl IntoIterator<Item = u64>,
    ) {
        if let Some(previous_layout) = previous_layout {
            self.dirty_widget_ids
                .retain(|widget_id| !layout_contains_widget_id(previous_layout, *widget_id));
        }
        self.mark_widgets_dirty(replacement);
    }

    /// Also true while binding repaints wait for their lazy flush (which
    /// [`Self::take_dirty_widget_ids`] does), even if no widget is bound.
    pub fn has_dirty_widget_ids(&self) -> bool {
        !self.dirty_widget_ids.is_empty() || self.vm.has_pending_binding_repaints()
    }

    pub fn replace_widget_bindings_from_layouts<'a>(
        &mut self,
        layouts: impl IntoIterator<Item = &'a LayoutNode>,
    ) {
        self.reactive_registry
            .replace_widget_bindings_from_layouts(layouts);
    }

    pub fn replace_widget_bindings_from_entry_lists<'a>(
        &mut self,
        entry_lists: impl IntoIterator<Item = &'a [(crate::vm::ReactiveBindingKey, u64)]>,
    ) {
        self.reactive_registry
            .replace_widget_bindings_from_entry_lists(entry_lists);
    }

    pub fn update_widget_bindings_with_tile_delta<'a>(
        &mut self,
        removed: impl IntoIterator<Item = &'a [(crate::vm::ReactiveBindingKey, u64)]>,
        added: impl IntoIterator<Item = &'a [(crate::vm::ReactiveBindingKey, u64)]>,
    ) {
        self.reactive_registry
            .update_widget_bindings_with_tile_delta(removed, added);
    }

    pub fn widget_bindings_revision(&self) -> u64 {
        self.reactive_registry.widget_bindings_revision()
    }

    pub fn last_ui_invalidation_trace(&self) -> Option<UiInvalidationTrace> {
        self.last_ui_invalidation_trace.clone()
    }

    pub fn ui_work_counters(&self) -> UiWorkCounters {
        self.ui_work_counters
    }

    pub(crate) fn has_pending_host_commands(&self) -> bool {
        !self.shared.borrow().queued_commands.is_empty()
    }

    pub(crate) fn drain_host_commands(&mut self) -> Vec<HostCommand> {
        let mut shared = self.shared.borrow_mut();
        std::mem::take(&mut shared.queued_commands)
    }

    pub(crate) fn lisp_bindings(&self) -> HashMap<String, String> {
        self.shared.borrow().lisp_bindings.clone()
    }

    /// The handler a global `bind-key` gave `key` (as stored: module
    /// qualified), if any.
    pub fn global_key_binding(&self, key: &str) -> Option<String> {
        self.shared.borrow().lisp_bindings.get(key).cloned()
    }

    pub(crate) fn take_pending_eval_buffer(&mut self) -> Option<BufferId> {
        let mut shared = self.shared.borrow_mut();
        shared.pending_eval_buffer.take()
    }

    pub(crate) fn take_pending_widget_reveal(&mut self) -> Option<(String, String)> {
        self.shared.borrow_mut().pending_widget_reveal.take()
    }

    /// Host-side entry for `reveal-widget` (the native goes through the
    /// same shared slot from Lisp).
    pub fn request_reveal_widget(&mut self, buffer: String, key: String) {
        self.shared.borrow_mut().pending_widget_reveal = Some((buffer, key));
    }

    pub(crate) fn take_pending_open_command_palette(&mut self) -> Option<Option<String>> {
        self.shared.borrow_mut().pending_open_command_palette.take()
    }

    pub(crate) fn take_pending_palette_prompt(&mut self) -> Option<PalettePrompt> {
        self.shared.borrow_mut().pending_palette_prompt.take()
    }

    pub(crate) fn take_pending_save(&mut self) -> bool {
        let mut shared = self.shared.borrow_mut();
        let pending = shared.pending_save;
        shared.pending_save = false;
        pending
    }

    pub(crate) fn take_pending_save_as(&mut self) -> Option<PathBuf> {
        self.shared.borrow_mut().pending_save_as.take()
    }

    pub(crate) fn take_pending_load(&mut self) -> bool {
        let mut shared = self.shared.borrow_mut();
        let pending = shared.pending_load;
        shared.pending_load = false;
        pending
    }

    pub(crate) fn take_pending_set_read_only(&mut self) -> Option<bool> {
        self.shared.borrow_mut().pending_set_read_only.take()
    }

    pub(crate) fn take_pending_set_buffer_styles(&mut self) -> Option<Vec<BufferTextStyle>> {
        self.shared.borrow_mut().pending_set_buffer_styles.take()
    }

    pub(crate) fn take_pending_mode_defs(&mut self) -> Vec<PendingModeDefinition> {
        std::mem::take(&mut self.shared.borrow_mut().pending_mode_defs)
    }

    pub(crate) fn take_pending_mode_bindings(&mut self) -> Vec<(String, String, String)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_mode_bindings)
    }

    pub(crate) fn take_pending_mode_completions(
        &mut self,
    ) -> Vec<(String, Vec<crate::mode::CompletionItem>)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_mode_completions)
    }

    pub(crate) fn take_pending_set_mode(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_set_mode.take()
    }

    pub(crate) fn take_pending_set_mode_for(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_set_mode_for)
    }

    pub(crate) fn take_pending_widget_tree(&mut self) -> Option<Value> {
        self.shared.borrow_mut().pending_widget_tree.take()
    }

    pub fn take_pending_buffer_widget_trees(&mut self) -> Vec<PendingUiUpdate> {
        std::mem::take(&mut self.shared.borrow_mut().pending_buffer_widget_trees)
    }

    pub(crate) fn take_pending_inline_widgets(&mut self) -> Option<PendingInlineWidgets> {
        self.shared.borrow_mut().pending_inline_widgets.take()
    }

    pub fn clear_subtree_effects_for_named_target(&mut self, target_name: &str) {
        self.vm.clear_subtree_effects_for_named_target(target_name);
        self.shared
            .borrow_mut()
            .pending_buffer_widget_trees
            .retain(|pending| match pending {
                PendingUiUpdate::ReplaceSubtree { target, .. } => {
                    target != &EffectTarget::BufferName(target_name.to_string())
                }
                PendingUiUpdate::FullTree(_) => true,
            });
    }

    pub(crate) fn take_pending_open_file(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_open_file.take()
    }

    pub(crate) fn take_pending_create_buffer(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_create_buffer.take()
    }

    pub(crate) fn take_pending_cleared_effect_sources(&mut self) -> Vec<ClearedEffectSource> {
        std::mem::take(&mut self.shared.borrow_mut().pending_cleared_effect_sources)
    }

    pub(crate) fn take_pending_scratch_buffers(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_scratch_buffers)
    }

    pub(crate) fn take_pending_switch_buffer(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_switch_buffer.take()
    }

    pub(crate) fn take_pending_set_text(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_set_text.take()
    }

    pub(crate) fn take_pending_set_text_for(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_set_text_for)
    }

    pub(crate) fn take_pending_append_text_for(&mut self) -> Vec<(String, String, String)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_append_text_for)
    }

    pub(crate) fn take_pending_append_lines_for(&mut self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_append_lines_for)
    }

    pub(crate) fn take_pending_remove_lines_for(&mut self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_remove_lines_for)
    }

    pub(crate) fn take_pending_set_lines(&mut self) -> Option<Vec<String>> {
        self.shared.borrow_mut().pending_set_lines.take()
    }

    pub(crate) fn take_pending_goto_line(&mut self) -> Option<usize> {
        self.shared.borrow_mut().pending_goto_line.take()
    }

    // ── Tiling pending operations ──────────────────────────────────────────

    pub(crate) fn take_pending_tile_ops(&mut self) -> Vec<TileOp> {
        std::mem::take(&mut self.shared.borrow_mut().pending_tile_ops)
    }

    pub(crate) fn take_pending_window_hide_status(&mut self) -> bool {
        let mut shared = self.shared.borrow_mut();
        let v = shared.pending_window_hide_status;
        shared.pending_window_hide_status = false;
        v
    }

    pub(crate) fn take_pending_resize_window(&mut self) -> Option<f64> {
        self.shared.borrow_mut().pending_resize_window.take()
    }

    pub(crate) fn take_pending_cycle_view_mode(&mut self) -> bool {
        let mut shared = self.shared.borrow_mut();
        let pending = shared.pending_cycle_view_mode;
        shared.pending_cycle_view_mode = false;
        pending
    }

    pub(crate) fn take_pending_toggle_line_numbers(&mut self) -> (bool, bool) {
        let mut shared = self.shared.borrow_mut();
        (
            std::mem::take(&mut shared.pending_toggle_line_numbers),
            std::mem::take(&mut shared.pending_toggle_global_line_numbers),
        )
    }

    pub(crate) fn take_pending_set_view_mode(&mut self) -> Option<String> {
        self.shared.borrow_mut().pending_set_view_mode.take()
    }

    pub(crate) fn take_pending_toasts(&mut self) -> Vec<(String, crate::host::ToastKind, Option<f32>)> {
        std::mem::take(&mut self.shared.borrow_mut().pending_toasts)
    }

    pub(crate) fn take_pending_set_text_zoom(&mut self) -> Option<f64> {
        self.shared.borrow_mut().pending_set_text_zoom.take()
    }

    pub(crate) fn take_pending_set_ui_zoom(&mut self) -> Option<f64> {
        self.shared.borrow_mut().pending_set_ui_zoom.take()
    }

    pub(crate) fn take_pending_theme_pick(&mut self) -> Option<Value> {
        self.shared.borrow_mut().pending_theme_pick.take()
    }

    pub(crate) fn take_pending_apply_theme(&mut self) -> Option<Value> {
        self.shared.borrow_mut().pending_apply_theme.take()
    }

    /// Apply a theme map by updating each reactive THEME field and syncing the
    /// global theme. This ensures the reactive namespace stays in sync.
    pub(crate) fn apply_theme_map(&mut self, map: Value) {
        let map = crate::theme::with_inherited_slots(map, &crate::theme::current());
        if let Value::Map(ref entries) = map {
            for (field, value) in entries {
                // Theme struct fields use underscores (status_ui_bg) but Lisp
                // keywords use hyphens (status-ui-bg). Convert to match.
                let field_name = field.replace('-', "_");
                self.set_reactive("THEME", &field_name, value.borrow().clone());
            }
        }
    }

    #[cfg(test)]
    pub fn drain_rendered_layouts(&mut self) -> Vec<Vec<String>> {
        std::mem::take(&mut self.rendered_layouts)
    }

    #[cfg(test)]
    pub fn debug_effect_count_for_module(&self, module: &std::path::Path) -> usize {
        self.vm.effect_count_for_module(module)
    }

    pub fn current_widget_tree(&self) -> Option<Value> {
        self.current_widget_tree.clone()
    }

    pub fn current_committed_ui_snapshot(&self) -> Option<CommittedBufferUiSnapshot> {
        self.current_committed_ui_snapshot.clone()
    }

    pub fn current_committed_ui_snapshot_generation(&self) -> Option<u64> {
        self.current_committed_ui_snapshot
            .as_ref()
            .map(|_| self.current_committed_ui_snapshot_generation)
    }

    fn commit_current_ui_snapshot(&mut self, snapshot: Option<CommittedBufferUiSnapshot>) {
        self.current_committed_ui_snapshot = snapshot;
        self.current_committed_ui_snapshot_generation = self
            .current_committed_ui_snapshot_generation
            .wrapping_add(1);
    }

    pub fn current_subtree_roots_for_field(&self, namespace: &str, field: &str) -> Vec<u64> {
        let Some(snapshot) = self.current_committed_ui_snapshot.as_ref() else {
            return Vec::new();
        };
        snapshot.subtree_roots_for_field(&ReactiveFieldKey::new(namespace, field))
    }

    pub fn layout_snapshot_for_tree(&mut self, tree: &Value) -> Option<Arc<LayoutNode>> {
        self.layout_snapshot_for_tree_with_viewport(tree, None)
    }

    pub fn layout_snapshot_for_tree_with_viewport(
        &mut self,
        tree: &Value,
        viewport: Option<(f32, f32)>,
    ) -> Option<Arc<LayoutNode>> {
        self.layout_snapshot_for_tree_with_viewport_and_offset(tree, viewport, 0)
    }

    pub fn layout_snapshot_for_tree_with_viewport_and_offset(
        &mut self,
        tree: &Value,
        viewport: Option<(f32, f32)>,
        widget_id_offset: u64,
    ) -> Option<Arc<LayoutNode>> {
        self.layout_snapshot_for_tree_with_geometry_and_offset(
            tree,
            viewport,
            self.layout_frame_viewport,
            self.layout_content_scroll,
            widget_id_offset,
        )
    }

    pub fn layout_snapshot_for_tree_with_geometry_and_offset(
        &mut self,
        tree: &Value,
        viewport: Option<(f32, f32)>,
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
        widget_id_offset: u64,
    ) -> Option<Arc<LayoutNode>> {
        let saved_tree = self.current_widget_tree.clone();
        let saved_committed_snapshot = self.current_committed_ui_snapshot.clone();
        let saved_committed_snapshot_generation = self.current_committed_ui_snapshot_generation;
        let saved_layout = self.current_layout.clone();
        let saved_revision = self.layout_revision;
        let saved_dirty = self.dirty_widget_ids.clone();
        let saved_force_layout_revision_bump = self.force_layout_revision_bump;
        let saved_widget_bindings = self.reactive_registry.widget_bindings_snapshot();
        #[cfg(test)]
        let saved_rendered_layouts = self.rendered_layouts.clone();
        let saved_cols = self.layout_cols;
        let saved_rows = self.layout_rows;
        let saved_frame_viewport = self.layout_frame_viewport;
        let saved_content_scroll = self.layout_content_scroll;
        let saved_widget_id_offset = self.widget_id_offset;

        if let Some((cols, rows)) = viewport {
            self.layout_cols = cols;
            self.layout_rows = rows;
        }
        self.layout_frame_viewport = frame_viewport;
        self.layout_content_scroll = content_scroll;
        self.widget_id_offset = widget_id_offset;

        // Snapshotting an arbitrary buffer/tree should not try to reuse against
        // the currently active layout; that mixes unrelated trees and inflates
        // both relayout work and profiling noise.
        freeze_widget_tree(tree);
        self.current_layout = None;
        self.current_widget_tree = Some(probed_shallow_clone("w2:snapshot-layout-store", &tree));
        self.commit_current_ui_snapshot(Some(CommittedBufferUiSnapshot::from_tree(
            probed_shallow_clone("w2:snapshot-layout-commit", &tree),
            None,
            Vec::new(),
        )));
        self.relayout_current_tree_because("layout-snapshot");
        let snapshot = self.current_layout.clone();

        self.current_widget_tree = saved_tree;
        self.current_committed_ui_snapshot = saved_committed_snapshot;
        self.current_committed_ui_snapshot_generation = saved_committed_snapshot_generation;
        self.current_layout = saved_layout;
        self.layout_revision = saved_revision;
        self.dirty_widget_ids = saved_dirty;
        self.force_layout_revision_bump = saved_force_layout_revision_bump;
        self.reactive_registry
            .restore_widget_bindings(saved_widget_bindings);
        #[cfg(test)]
        {
            self.rendered_layouts = saved_rendered_layouts;
        }
        self.layout_cols = saved_cols;
        self.layout_rows = saved_rows;
        self.layout_frame_viewport = saved_frame_viewport;
        self.layout_content_scroll = saved_content_scroll;
        self.widget_id_offset = saved_widget_id_offset;
        snapshot
    }

    pub(crate) fn relayout_subtree_for_tree_with_viewport(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        child_path: &[usize],
        viewport: Option<(f32, f32)>,
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
        dirty_widget_ids: &mut Vec<u64>,
    ) -> Result<LayoutNode, String> {
        self.relayout_subtree_paths_for_tree_with_viewport(
            existing,
            tree,
            &[child_path],
            viewport,
            frame_viewport,
            content_scroll,
            dirty_widget_ids,
        )
    }

    pub(crate) fn relayout_subtree_paths_for_tree_with_viewport(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        child_paths: &[&[usize]],
        viewport: Option<(f32, f32)>,
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
        dirty_widget_ids: &mut Vec<u64>,
    ) -> Result<LayoutNode, String> {
        let (cols, rows) = viewport.unwrap_or((self.layout_cols, self.layout_rows));
        let mut engine = if let Some(measurer) = self.text_measurer.as_deref() {
            LayoutEngine::with_text_measurer_exact(
                cols,
                rows,
                self.layout_aspect,
                measurer,
                self.layout_cell_w,
                self.layout_cell_h,
            )
        } else {
            LayoutEngine::new_exact(cols, rows, self.layout_aspect)
        };
        engine.frame_viewport = frame_viewport;
        engine.content_scroll = content_scroll;
        relayout_subtree_paths_result(existing, tree, child_paths, dirty_widget_ids, &engine)
    }

    pub(crate) fn relayout_fixed_rect_subtree_paths_in_place_for_tree_with_viewport(
        &self,
        existing: &mut Arc<LayoutNode>,
        tree: &Value,
        child_paths: &[&[usize]],
        viewport: Option<(f32, f32)>,
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
        dirty_widget_ids: &mut Vec<u64>,
    ) -> Result<bool, String> {
        let (cols, rows) = viewport.unwrap_or((self.layout_cols, self.layout_rows));
        let mut engine = if let Some(measurer) = self.text_measurer.as_deref() {
            LayoutEngine::with_text_measurer_exact(
                cols,
                rows,
                self.layout_aspect,
                measurer,
                self.layout_cell_w,
                self.layout_cell_h,
            )
        } else {
            LayoutEngine::new_exact(cols, rows, self.layout_aspect)
        };
        engine.frame_viewport = frame_viewport;
        engine.content_scroll = content_scroll;
        relayout_fixed_rect_subtree_paths_in_place(
            existing,
            tree,
            child_paths,
            dirty_widget_ids,
            &engine,
        )
    }

    /// Lay `tree` out from scratch with this runtime's text measurer and cell
    /// metrics, touching no runtime state. Perf probes use it to time the
    /// cold full-layout pass in isolation from reuse and reconciliation.
    pub fn full_layout_for_tree(
        &self,
        tree: &Value,
        viewport: (f32, f32),
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
    ) -> Option<LayoutNode> {
        let (cols, rows) = viewport;
        let mut engine = if let Some(measurer) = self.text_measurer.as_deref() {
            LayoutEngine::with_text_measurer_exact(
                cols,
                rows,
                self.layout_aspect,
                measurer,
                self.layout_cell_w,
                self.layout_cell_h,
            )
        } else {
            LayoutEngine::new_exact(cols, rows, self.layout_aspect)
        };
        engine.frame_viewport = frame_viewport;
        engine.content_scroll = content_scroll;
        engine.layout(tree)
    }

    pub fn has_text_measurer(&self) -> bool {
        self.text_measurer.is_some()
    }

    /// Reconcile a cached layout against a changed widget tree, reusing every
    /// unchanged descendant and rebuilding changed subtrees in place when the
    /// change occupies exactly the space its predecessor did (see
    /// `layout::reconcile_layout_node`). Errs when a changed subtree needs
    /// different space, in which case the caller falls back to a full
    /// relayout.
    pub(crate) fn reconcile_layout_for_tree_with_viewport(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        viewport: Option<(f32, f32)>,
        frame_viewport: Option<crate::layout::Rect>,
        content_scroll: (f32, f32),
        dirty_widget_ids: &mut Vec<u64>,
    ) -> Result<(LayoutNode, usize), String> {
        let (cols, rows) = viewport.unwrap_or((self.layout_cols, self.layout_rows));
        let mut engine = if let Some(measurer) = self.text_measurer.as_deref() {
            LayoutEngine::with_text_measurer_exact(
                cols,
                rows,
                self.layout_aspect,
                measurer,
                self.layout_cell_w,
                self.layout_cell_h,
            )
        } else {
            LayoutEngine::new_exact(cols, rows, self.layout_aspect)
        };
        engine.frame_viewport = frame_viewport;
        engine.content_scroll = content_scroll;
        crate::layout::reconcile_layout_node(existing, tree, &engine, dirty_widget_ids)
    }

    /// Clear the current widget tree and layout without destroying reactive effects.
    /// Used when switching to a buffer/tile that has no widget tree.
    pub fn clear_current_widget_tree(&mut self) {
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_widget_tree = None;
        self.commit_current_ui_snapshot(None);
        self.current_layout = None;
        self.reactive_registry
            .replace_widget_bindings_from_layout(None);
        self.layout_revision = self.layout_revision.wrapping_add(1);
    }

    pub fn layout_rows(&self) -> u16 {
        self.layout_rows.floor().max(1.0) as u16
    }

    pub fn layout_cols(&self) -> u16 {
        self.layout_cols.floor().max(1.0) as u16
    }

    pub fn layout_rows_exact(&self) -> f32 {
        self.layout_rows
    }

    pub fn layout_cols_exact(&self) -> f32 {
        self.layout_cols
    }

    pub fn set_widget_tree(&mut self, tree: Value) {
        // Replace the visual widget tree without destroying reactive effects.
        // Effects from other buffers must survive buffer switches.
        freeze_widget_tree(&tree);
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.current_widget_tree = Some(probed_shallow_clone("w2:set-widget-tree-store", &tree));
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.commit_current_ui_snapshot(Some(CommittedBufferUiSnapshot::from_tree(
            probed_shallow_clone("w2:set-widget-tree-commit", &tree),
            current_buffer_id,
            Vec::new(),
        )));
        self.relayout_current_tree_because("set-widget-tree");
    }

    pub(crate) fn position_current_layout(
        &mut self,
        positioner: impl FnOnce(&mut LayoutNode) -> bool,
    ) {
        let Some(current) = self.current_layout.as_ref() else {
            return;
        };
        let mut positioned = (**current).clone();
        if positioner(&mut positioned) {
            self.current_layout = Some(Arc::new(positioned));
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
    }

    /// Restore a previously saved widget tree for display only,
    /// without clearing reactive effects.
    pub fn restore_widget_tree(&mut self, tree: Value) {
        freeze_widget_tree(&tree);
        self.current_widget_tree =
            Some(probed_shallow_clone("w2:restore-widget-tree-store", &tree));
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.commit_current_ui_snapshot(Some(CommittedBufferUiSnapshot::from_tree(
            probed_shallow_clone("w2:restore-widget-tree-commit", &tree),
            current_buffer_id,
            Vec::new(),
        )));
        self.relayout_current_tree_because("restore-widget-tree");
        // Force layout revision bump so GPU caches rebuild
        self.layout_revision = self.layout_revision.wrapping_add(1);
    }

    /// Restore a previously saved widget tree and, when available, its cached
    /// layout for the viewport that is about to become active.
    pub fn restore_widget_tree_with_cached_layout(
        &mut self,
        tree: Value,
        snapshot: Option<CommittedBufferUiSnapshot>,
        cached_layout: Option<Arc<LayoutNode>>,
        viewport: Option<(f32, f32)>,
        widget_id_offset: u64,
        layout_revision: u64,
    ) {
        let viewport = viewport.map(|(cols, rows)| (cols.max(1.0), rows.max(1.0)));
        if let Some((cols, rows)) = viewport {
            self.layout_cols = cols;
            self.layout_rows = rows;
        }
        self.widget_id_offset = widget_id_offset;
        freeze_widget_tree(&tree);
        self.current_widget_tree = Some(tree.clone());
        let snapshot = snapshot.or_else(|| {
            Some(CommittedBufferUiSnapshot::from_tree(
                tree,
                self.shared.borrow().current_buffer_id,
                Vec::new(),
            ))
        });
        self.commit_current_ui_snapshot(snapshot);
        let cached_layout = cached_layout.filter(|layout| {
            viewport.is_none_or(|(cols, rows)| {
                crate::layout::layout_root_matches_viewport(layout.as_ref(), cols, rows)
            })
        });
        if let Some(layout) = cached_layout {
            let previous_layout = self.current_layout.clone();
            self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
            self.current_layout = Some(layout);
            self.reactive_registry
                .replace_widget_bindings_from_layout(self.current_layout.as_deref());
            self.layout_revision = layout_revision.wrapping_add(1);
        } else {
            self.current_layout = None;
            self.relayout_current_tree_because("restore-cached-layout-miss");
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
    }

    pub fn adopt_current_widget_tree_snapshot(
        &mut self,
        tree: Value,
        snapshot: Option<CommittedBufferUiSnapshot>,
        widget_id_offset: u64,
    ) {
        self.widget_id_offset = widget_id_offset;
        freeze_widget_tree(&tree);
        self.current_widget_tree = Some(tree.clone());
        let snapshot = snapshot.or_else(|| {
            Some(CommittedBufferUiSnapshot::from_tree(
                tree,
                self.shared.borrow().current_buffer_id,
                Vec::new(),
            ))
        });
        self.commit_current_ui_snapshot(snapshot);
        self.relayout_current_tree_because("adopt-snapshot");
        self.layout_revision = self.layout_revision.wrapping_add(1);
    }

    fn replace_current_subtree_without_relayout(
        &mut self,
        subtree_root_id: u64,
        tree: Value,
        reactive_dependencies: Vec<ReactiveFieldKey>,
    ) -> bool {
        let Some(snapshot) = self.current_committed_ui_snapshot.take() else {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some("missing-snapshot".to_string());
            }
            return false;
        };
        if let Some(reason) = snapshot.subtree_replace_failure_reason(subtree_root_id, &tree) {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some(reason.to_string());
            }
            self.current_committed_ui_snapshot = Some(snapshot);
            return false;
        }
        let Some(merged) = snapshot.replacing_subtree(subtree_root_id, tree, reactive_dependencies)
        else {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some("replace-missed".to_string());
            }
            return false;
        };
        self.current_widget_tree = Some(merged.tree.clone());
        self.commit_current_ui_snapshot(Some(merged));
        if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
            trace.subtree_failure_reason = None;
        }
        true
    }

    fn replace_current_subtrees_without_relayout(
        &mut self,
        replacements: &[(u64, Value, Vec<ReactiveFieldKey>)],
    ) -> bool {
        if replacements.is_empty() {
            return false;
        }
        let Some(snapshot) = self.current_committed_ui_snapshot.take() else {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some("missing-snapshot".to_string());
            }
            return false;
        };
        let Some(merged) = snapshot.clone().replacing_subtrees(replacements) else {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some("replace-batch-missed".to_string());
            }
            self.current_committed_ui_snapshot = Some(snapshot);
            return false;
        };
        self.current_widget_tree = Some(merged.tree.clone());
        self.commit_current_ui_snapshot(Some(merged));
        if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
            trace.subtree_failure_reason = None;
        }
        true
    }

    fn relayout_current_layout_for_subtrees(
        &mut self,
        subtree_roots: &[u64],
    ) -> Result<(), String> {
        let relayout_started = Instant::now();
        if subtree_roots.is_empty() {
            return Ok(());
        }
        let tree = self
            .current_widget_tree
            .as_ref()
            .ok_or_else(|| "missing-tree".to_string())?;
        let previous_layout = self
            .current_layout
            .clone()
            .ok_or_else(|| "missing-layout".to_string())?;
        let mut roots = subtree_roots.to_vec();
        roots.sort_unstable();
        roots.dedup();
        let paths = subtree_root_paths(previous_layout.as_ref());
        let mut child_paths: Vec<&[usize]> = Vec::with_capacity(roots.len());
        for &subtree_root_id in &roots {
            let Some(child_path) = paths.get(&subtree_root_id) else {
                return Err(format!("missing-subtree-path:{subtree_root_id}"));
            };
            child_paths.push(child_path.as_slice());
        }
        let mut dirty_widget_ids = Vec::new();
        // Fast path: paint-only batched in-place reuse in one traversal. The
        // previous layout stays shared, so this pays one full-tree clone for
        // the whole batch (not one per root); geometry is guaranteed unchanged.
        let mut layout = previous_layout.clone();
        let (used_partial_relayout, geometry_changed) =
            match reuse_layout_node_for_subtree_paths_in_place(
                &mut layout,
                tree,
                &child_paths,
                &mut dirty_widget_ids,
            ) {
                Ok(()) => (false, false),
                Err(reuse_reason) => {
                    dirty_widget_ids.clear();
                    match self.relayout_fixed_rect_subtree_paths_in_place_for_tree_with_viewport(
                        &mut layout,
                        tree,
                        &child_paths,
                        None,
                        self.layout_frame_viewport,
                        self.layout_content_scroll,
                        &mut dirty_widget_ids,
                    ) {
                        Ok(geom_changed) => (true, geom_changed),
                        Err(_) => {
                            dirty_widget_ids.clear();
                            let updated = self
                                .relayout_subtree_paths_for_tree_with_viewport(
                                    previous_layout.as_ref(),
                                    tree,
                                    &child_paths,
                                    None,
                                    self.layout_frame_viewport,
                                    self.layout_content_scroll,
                                    &mut dirty_widget_ids,
                                )
                                .map_err(|relayout_reason| {
                                    format!(
                                        "batched-reuse:{reuse_reason}; partial-relayout:{relayout_reason}"
                                    )
                                })?;
                            let geom_changed = !same_normal_flow_layout_geometry(
                                previous_layout.as_ref(),
                                &updated,
                            );
                            layout = Arc::new(updated);
                            (true, geom_changed)
                        }
                    }
                }
            };
        for child_path in &child_paths {
            let Some(old_child) = layout_node_at_path(previous_layout.as_ref(), child_path) else {
                continue;
            };
            let Some(new_child) = layout_node_at_path(layout.as_ref(), child_path) else {
                continue;
            };
            self.reactive_registry
                .replace_widget_bindings_for_layout_subtree(old_child, new_child);
        }
        let mut combined_dirty_widget_ids = std::mem::take(&mut self.dirty_widget_ids);
        combined_dirty_widget_ids.extend(dirty_widget_ids);
        combined_dirty_widget_ids.sort_unstable();
        combined_dirty_widget_ids.dedup();
        self.current_layout = Some(layout);
        self.dirty_widget_ids = combined_dirty_widget_ids;
        if geometry_changed || self.force_layout_revision_bump {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        self.force_layout_revision_bump = false;
        self.update_last_trace_relayout(
            if used_partial_relayout {
                "subtree-relayout"
            } else {
                "subtree-reuse"
            },
            None,
            relayout_started.elapsed(),
        );
        self.ui_work_counters.relayout_reused += 1;
        self.ui_work_counters.relayout_subtree += 1;
        self.perf_stats
            .note_relayout(true, true, relayout_started.elapsed(), None);
        Ok(())
    }

    pub(crate) fn try_upgrade_full_tree_to_current_subtree(
        &mut self,
        pending: &PendingWidgetTree,
    ) -> bool {
        self.try_upgrade_full_tree_to_current_subtree_without_relayout(pending)
            .inspect(|upgraded| {
                if *upgraded {
                    self.relayout_current_tree_because("subtree-upgrade");
                    self.layout_revision = self.layout_revision.wrapping_add(1);
                }
            })
            .unwrap_or(false)
    }

    fn try_upgrade_full_tree_to_current_subtree_without_relayout(
        &mut self,
        pending: &PendingWidgetTree,
    ) -> Option<bool> {
        let Some(snapshot) = self.current_committed_ui_snapshot.as_ref() else {
            return None;
        };
        let Some(subtree_root_id) =
            snapshot.matching_non_root_subtree_root_id_for_tree(&pending.tree)
        else {
            return Some(false);
        };
        Some(self.replace_current_subtree_without_relayout(
            subtree_root_id,
            probed_shallow_clone("w2:upgrade-full-tree-subtree", &pending.tree),
            pending.reactive_dependencies.clone(),
        ))
    }

    pub fn clear_layout_effects(&mut self) {
        let current_buffer_id = self.shared.borrow().current_buffer_id;
        self.vm.clear_effects_for_owner(current_buffer_id);
        let previous_layout = self.current_layout.clone();
        self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
        self.current_layout = None;
        self.reactive_registry
            .replace_widget_bindings_from_layout(None);
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.current_widget_tree = None;
        self.commit_current_ui_snapshot(None);
        self.shared
            .borrow_mut()
            .pending_cleared_effect_sources
            .push(ClearedEffectSource {
                source_buffer_id: current_buffer_id,
                runtime_generation: self.current_committed_ui_snapshot_generation,
            });
        #[cfg(test)]
        self.rendered_layouts.clear();
    }

    fn flush_widget_trees(&mut self) -> ReactiveFlushStats {
        let mut trees = std::mem::take(&mut self.vm.pending_widget_trees);
        crate::vm::VM::drop_parked_updates(&mut trees);
        let pending_widget_tree_count = trees.len();
        let (current_buffer_id, current_buffer_name) = {
            let shared = self.shared.borrow();
            (shared.current_buffer_id, shared.current_buffer_name.clone())
        };
        let target_is_active = |target: &EffectTarget| match target {
            EffectTarget::Observer => false,
            EffectTarget::BufferId(id) => *id == current_buffer_id,
            EffectTarget::BufferName(name) => *name == current_buffer_name,
        };
        // If a newly-produced update targets the now-active buffer, drain any
        // older queued updates for that same buffer from `pending_buffer_widget_trees`
        // and apply them strictly BEFORE the newer batch. Otherwise the newer
        // update commits directly to `current_widget_tree` while the older
        // queued update stays behind and clobbers it on the next editor flush.
        let mut prior_active_pending = Vec::new();
        if trees.iter().any(|pending| target_is_active(pending.target())) {
            let mut shared = self.shared.borrow_mut();
            let mut kept = Vec::with_capacity(shared.pending_buffer_widget_trees.len());
            for queued in shared.pending_buffer_widget_trees.drain(..) {
                if target_is_active(queued.target()) {
                    prior_active_pending.push(queued);
                } else {
                    kept.push(queued);
                }
            }
            shared.pending_buffer_widget_trees = kept;
        }
        let trace = trace_ui_enabled();
        if trace && pending_widget_tree_count > 0 {
            eprintln!(
                "[ui-trace][flush] pending={} active_buffer_id={:?} active_buffer_name={}",
                pending_widget_tree_count, current_buffer_id, current_buffer_name
            );
        }
        let mut affected_buffers = HashSet::new();
        let mut active_buffer_targets = 0usize;
        let mut inactive_buffer_targets = 0usize;
        let mut full_buffer_reruns = 0usize;
        let mut subtree_reruns = 0usize;
        let mut reevaluated_subtree_roots = 0usize;
        let mut pending_subtree_patch_count = 0usize;
        let mut active_tree_requires_full_relayout = false;
        let mut active_changed_subtree_roots = Vec::new();
        let mut active_subtree_replacements: Vec<ActiveSubtreeReplacement> = Vec::new();
        let mut inactive_pending = Vec::new();
        let flush_active_subtree_replacements =
            |runtime: &mut Self,
             replacements: &mut Vec<ActiveSubtreeReplacement>,
             active_changed_subtree_roots: &mut Vec<u64>,
             fallback_pending: &mut Vec<PendingUiUpdate>| {
                if replacements.is_empty() {
                    return;
                }
                let batch = replacements
                    .iter()
                    .map(|replacement| {
                        (
                            replacement.subtree_root_id,
                            probed_shallow_clone("w2:flush-subtree-batch", &replacement.tree),
                            replacement.reactive_dependencies.clone(),
                        )
                    })
                    .collect::<Vec<_>>();
                if runtime.replace_current_subtrees_without_relayout(&batch) {
                    active_changed_subtree_roots.extend(
                        replacements
                            .iter()
                            .map(|replacement| replacement.subtree_root_id),
                    );
                } else {
                    if trace {
                        eprintln!(
                            "[ui-trace][flush] active subtree batch missed; delegating {} patches to editor buffer snapshots",
                            replacements.len()
                        );
                    }
                    fallback_pending.extend(replacements.drain(..).map(|replacement| {
                        PendingUiUpdate::ReplaceSubtree {
                            source_buffer_id: replacement.source_buffer_id,
                            source_file: replacement.source_file,
                            target: replacement.target,
                            subtree_root_id: replacement.subtree_root_id,
                            tree: replacement.tree,
                            reactive_dependencies: replacement.reactive_dependencies,
                        }
                    }));
                    return;
                }
                replacements.clear();
            };
        for (is_prior, batch_trees) in [(true, prior_active_pending), (false, trees)] {
            if !is_prior {
                flush_active_subtree_replacements(
                    self,
                    &mut active_subtree_replacements,
                    &mut active_changed_subtree_roots,
                    &mut inactive_pending,
                );
            }
            for pending in batch_trees {
                if !is_prior {
                    affected_buffers.insert(effect_target_label(pending.target()));
                }
                let targets_active_buffer = target_is_active(pending.target());
                if trace && !is_prior {
                    let kind = match &pending {
                        PendingUiUpdate::FullTree(_) => "full",
                        PendingUiUpdate::ReplaceSubtree { .. } => "subtree",
                    };
                    eprintln!(
                        "[ui-trace][flush] item kind={} target={} active={}",
                        kind,
                        effect_target_label(pending.target()),
                        targets_active_buffer
                    );
                }
                if targets_active_buffer {
                    if !is_prior {
                        active_buffer_targets += 1;
                    }
                    match &pending {
                        PendingUiUpdate::FullTree(pending) => {
                            if let Some(true) =
                                self.current_committed_ui_snapshot
                                    .as_ref()
                                    .and_then(|snapshot| {
                                        snapshot
                                            .matching_non_root_subtree_root_id_for_tree(&pending.tree)
                                            .map(|subtree_root_id| {
                                                active_subtree_replacements.push(
                                                    ActiveSubtreeReplacement {
                                                        source_buffer_id: pending.source_buffer_id,
                                                        source_file: pending.source_file.clone(),
                                                        target: pending.target.clone(),
                                                        subtree_root_id,
                                                        tree: probed_shallow_clone(
                                                            "w2:flush-full-as-subtree",
                                                            &pending.tree,
                                                        ),
                                                        reactive_dependencies: pending
                                                            .reactive_dependencies
                                                            .clone(),
                                                    },
                                                );
                                                true
                                            })
                                    })
                            {
                                if !is_prior {
                                    subtree_reruns += 1;
                                    reevaluated_subtree_roots += 1;
                                    pending_subtree_patch_count += 1;
                                }
                            } else {
                                flush_active_subtree_replacements(
                                    self,
                                    &mut active_subtree_replacements,
                                    &mut active_changed_subtree_roots,
                                    &mut inactive_pending,
                                );
                                if !is_prior {
                                    full_buffer_reruns += 1;
                                }
                                let unchanged = self
                                    .current_widget_tree
                                    .as_ref()
                                    .is_some_and(|current| *current == pending.tree);
                                if !unchanged {
                                    self.current_widget_tree = Some(probed_shallow_clone(
                                        "w2:flush-full-tree-store",
                                        &pending.tree,
                                    ));
                                    self.commit_current_ui_snapshot(Some(
                                        CommittedBufferUiSnapshot::from_tree(
                                            probed_shallow_clone(
                                                "w2:flush-full-tree-commit",
                                                &pending.tree,
                                            ),
                                            pending.source_buffer_id,
                                            pending.reactive_dependencies.clone(),
                                        ),
                                    ));
                                    active_tree_requires_full_relayout = true;
                                } else {
                                    self.commit_current_ui_snapshot(Some(
                                        CommittedBufferUiSnapshot::from_tree(
                                            probed_shallow_clone(
                                                "w2:flush-unchanged-tree-commit",
                                                &pending.tree,
                                            ),
                                            pending.source_buffer_id,
                                            pending.reactive_dependencies.clone(),
                                        ),
                                    ));
                                }
                            }
                        }
                        PendingUiUpdate::ReplaceSubtree {
                            source_buffer_id,
                            subtree_root_id,
                            tree,
                            reactive_dependencies,
                            ..
                        } => {
                            active_subtree_replacements.push(ActiveSubtreeReplacement {
                                source_buffer_id: *source_buffer_id,
                                source_file: pending.source_file().map(PathBuf::from),
                                target: pending.target().clone(),
                                subtree_root_id: *subtree_root_id,
                                tree: probed_shallow_clone("w2:flush-replace-subtree", tree),
                                reactive_dependencies: reactive_dependencies.clone(),
                            });
                            if !is_prior {
                                subtree_reruns += 1;
                                reevaluated_subtree_roots += 1;
                                pending_subtree_patch_count += 1;
                            }
                        }
                    }
                } else {
                    inactive_buffer_targets += 1;
                    if matches!(&pending, PendingUiUpdate::FullTree(_)) {
                        full_buffer_reruns += 1;
                    }
                    inactive_pending.push(pending);
                }
            }
        }
        flush_active_subtree_replacements(
            self,
            &mut active_subtree_replacements,
            &mut active_changed_subtree_roots,
            &mut inactive_pending,
        );
        if active_tree_requires_full_relayout {
            self.relayout_current_tree_because("reactive-full-tree");
            self.layout_revision = self.layout_revision.wrapping_add(1);
        } else if !active_changed_subtree_roots.is_empty()
            && let Err(reason) =
                self.relayout_current_layout_for_subtrees(&active_changed_subtree_roots)
        {
            if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
                trace.subtree_failure_reason = Some(reason);
            }
            self.relayout_current_tree_because("reactive-subtree-fallback");
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        if trace && pending_widget_tree_count > 0 {
            let active_tree_changed =
                active_tree_requires_full_relayout || !active_changed_subtree_roots.is_empty();
            eprintln!(
                "[ui-trace][flush] complete active_changed={} active_targets={} inactive_targets={} full={} subtree={} patches={}",
                active_tree_changed,
                active_buffer_targets,
                inactive_buffer_targets,
                full_buffer_reruns,
                subtree_reruns,
                pending_subtree_patch_count
            );
        }
        self.shared
            .borrow_mut()
            .pending_buffer_widget_trees
            .extend(inactive_pending);
        let mut affected_buffers = affected_buffers.into_iter().collect::<Vec<_>>();
        affected_buffers.sort();
        self.ui_work_counters.full_buffer_reruns += full_buffer_reruns as u64;
        self.ui_work_counters.subtree_reruns += subtree_reruns as u64;
        self.ui_work_counters.reevaluated_subtree_roots +=
            reevaluated_subtree_roots as u64;
        ReactiveFlushStats {
            widget_tree_flushes: pending_widget_tree_count,
            pending_widget_tree_count,
            affected_buffers,
            active_buffer_targets,
            inactive_buffer_targets,
            full_buffer_reruns,
            subtree_reruns,
            reevaluated_subtree_roots,
            pending_subtree_patch_count,
        }
    }

    /// Relayout the current tree, recording `cause` as the call site that asked
    /// for it.
    ///
    /// Most callers null `current_layout` before calling in, which destroys the
    /// `previous_layout` the reuse path needs *and* the input
    /// `reuse_layout_failure_reason` is derived from — so the profiler used to
    /// report those relayouts as `fail=-`, with no way to tell which setter
    /// fired. `cause` is the fallback reason so `[ui-profile][runtime] fail=`
    /// names the caller instead.
    fn relayout_current_tree_because(&mut self, cause: &'static str) {
        let relayout_started = Instant::now();
        let previous_layout = self.current_layout.clone();
        let Some(tree) = self.current_widget_tree.as_ref() else {
            let had_layout = previous_layout.is_some();
            self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
            self.current_layout = None;
            self.reactive_registry
                .replace_widget_bindings_from_layout(None);
            if had_layout {
                self.layout_revision = self.layout_revision.wrapping_add(1);
            }
            self.update_last_trace_relayout("clear", None, relayout_started.elapsed());
            self.ui_work_counters.relayout_reused += 1;
            self.perf_stats
                .note_relayout(true, false, relayout_started.elapsed(), None);
            return;
        };
        let mut dirty_widget_ids = Vec::new();
        if let Some(existing) = previous_layout.as_ref()
            && let Some(updated) = reuse_layout_node(existing.as_ref(), tree, &mut dirty_widget_ids)
        {
            let geometry_changed = !same_normal_flow_layout_geometry(existing.as_ref(), &updated);
            #[cfg(test)]
            self.rendered_layouts
                .push(crate::layout::format_layout_tree_lines(&updated, 0));
            self.current_layout = Some(Arc::new(updated));
            self.reactive_registry
                .replace_widget_bindings_from_layout(self.current_layout.as_deref());
            self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), dirty_widget_ids);
            if geometry_changed || self.force_layout_revision_bump {
                self.layout_revision = self.layout_revision.wrapping_add(1);
            }
            self.force_layout_revision_bump = false;
            self.update_last_trace_relayout("reuse", None, relayout_started.elapsed());
            self.ui_work_counters.relayout_reused += 1;
            self.perf_stats
                .note_relayout(true, false, relayout_started.elapsed(), None);
            return;
        }
        let failure_reason = previous_layout
            .as_ref()
            .and_then(|existing| reuse_layout_failure_reason(existing.as_ref(), tree))
            .or_else(|| Some(format!("cleared:{cause}")));
        let mut engine = if let Some(measurer) = self.text_measurer.as_deref() {
            LayoutEngine::with_text_measurer_exact(
                self.layout_cols,
                self.layout_rows,
                self.layout_aspect,
                measurer,
                self.layout_cell_w,
                self.layout_cell_h,
            )
        } else {
            LayoutEngine::new_exact(self.layout_cols, self.layout_rows, self.layout_aspect)
        };
        engine.frame_viewport = self.layout_frame_viewport;
        engine.content_scroll = self.layout_content_scroll;
        if let Some(layout) = engine.layout_with_id_offset(tree, self.widget_id_offset) {
            let geometry_changed = previous_layout
                .as_ref()
                .is_none_or(|existing| !same_normal_flow_layout_geometry(existing.as_ref(), &layout));
            #[cfg(test)]
            self.rendered_layouts
                .push(crate::layout::format_layout_tree_lines(&layout, 0));
            self.current_layout = Some(Arc::new(layout));
            self.reactive_registry
                .replace_widget_bindings_from_layout(self.current_layout.as_deref());
            if geometry_changed {
                self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
                self.layout_revision = self.layout_revision.wrapping_add(1);
            } else if self.force_layout_revision_bump {
                self.layout_revision = self.layout_revision.wrapping_add(1);
                self.replace_dirty_widget_ids_for_layout(previous_layout.as_deref(), []);
            } else if let Some(layout) = self.current_layout.as_ref() {
                let shader_widget_ids = collect_shader_widget_ids(layout);
                self.replace_dirty_widget_ids_for_layout(
                    previous_layout.as_deref(),
                    shader_widget_ids,
                );
            }
            self.force_layout_revision_bump = false;
            self.update_last_trace_relayout(
                "full",
                failure_reason.clone(),
                relayout_started.elapsed(),
            );
            self.ui_work_counters.relayout_full += 1;
            self.perf_stats
                .note_relayout(false, false, relayout_started.elapsed(), failure_reason);
        }
    }

    fn update_last_trace_relayout(
        &mut self,
        mode: &str,
        failure_reason: Option<String>,
        elapsed: Duration,
    ) {
        if let Some(trace) = self.last_ui_invalidation_trace.as_mut() {
            trace.relayout_mode = Some(mode.to_string());
            trace.relayout_duration = elapsed;
            trace.relayout_failure_reason = failure_reason;
        }
    }

    fn invalidate_symbol_cache(&mut self) {
        self.symbol_revision = self.symbol_revision.wrapping_add(1);
        self.cached_completion_symbols = None;
        self.cached_completion_metadata = None;
        self.cached_module_completions = None;
    }
}

fn discover_module_completions(roots: &[crate::hot_reload::ModuleLoadRoot]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for root in roots {
        if let Some(prefix) = &root.module_prefix {
            names.insert(prefix.clone());
        }

        let mut files = Vec::new();
        collect_module_source_files(&root.path, &mut HashSet::new(), &mut files);
        for path in files {
            let Ok(relative) = path.strip_prefix(&root.path) else {
                continue;
            };
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok((Some(module), _)) = crate::modules::inspect_exports(&source) else {
                continue;
            };
            let relative_module = match &root.module_prefix {
                Some(prefix) => {
                    let Some(suffix) = module
                        .strip_prefix(prefix)
                        .and_then(|suffix| suffix.strip_prefix('.'))
                    else {
                        continue;
                    };
                    suffix
                }
                None => module.as_str(),
            };
            if crate::modules::module_relative_file_candidates(relative_module)
                .iter()
                .any(|candidate| candidate == relative)
            {
                names.insert(module);
            }
        }
    }
    names.into_iter().collect()
}

fn collect_module_source_files(
    root: &std::path::Path,
    visited_directories: &mut HashSet<PathBuf>,
    files: &mut Vec<PathBuf>,
) {
    let Ok(canonical_root) = root.canonicalize() else {
        return;
    };
    if !visited_directories.insert(canonical_root) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_module_source_files(&path, visited_directories, files);
        } else if path.is_file() && path.extension().is_some_and(|ext| ext == "lisp") {
            files.push(path);
        }
    }
}

fn collect_shader_widget_ids(node: &LayoutNode) -> Vec<u64> {
    let mut ids = Vec::new();
    collect_shader_widget_ids_recursive(node, &mut ids);
    ids
}

fn effect_target_label(target: &EffectTarget) -> String {
    match target {
        EffectTarget::Observer => "observer".to_string(),
        EffectTarget::BufferId(Some(id)) => format!("buf#{id}"),
        EffectTarget::BufferId(None) => "active-buffer".to_string(),
        EffectTarget::BufferName(name) => name.clone(),
    }
}

fn layout_node_at_path<'a>(node: &'a LayoutNode, path: &[usize]) -> Option<&'a LayoutNode> {
    let mut current = node;
    for index in path {
        current = current.children.get(*index)?;
    }
    Some(current)
}

fn collect_shader_widget_ids_recursive(node: &LayoutNode, ids: &mut Vec<u64>) {
    if matches!(
        node.widget_type.as_str(),
        "slider" | "hslider" | "vslider" | "toggle" | "matrix" | "knob"
    ) {
        ids.push(node.widget_id);
    }
    for child in &node.children {
        collect_shader_widget_ids_recursive(child, ids);
    }
}

#[cfg(test)]
mod theme_shader_recompile_tests {
    use crate::backend::Color;
    use crate::parser::Expression;
    use crate::ui::theme;
    use crate::widget_render::sdf_widget::{SdfWidgetDef, register_sdf_widget, sdf_widget_def};

    fn parse_one(src: &str) -> Expression {
        let tokens = crate::parser::Parser::new(src.to_string()).parse().unwrap();
        let mut ast = crate::parser::ASTParser::new(tokens);
        ast.parse().unwrap().into_iter().next().unwrap()
    }

    #[test]
    fn theme_change_reemits_keyword_baked_shaders() {
        let expr = parse_one("(sdf/layer (sdf/fill (- x 0.5) :accent))");
        let options = crate::lang::sdf_codegen::SdfShaderOptions::from_env().unwrap();
        let baked = super::compile_sdf_for_platform_backend(&expr, &[], options).unwrap();
        register_sdf_widget(SdfWidgetDef {
            name: "theme-recompile-probe".into(),
            shader_source: baked.shader_source.clone(),
            sdf_expr: expr,
            state_uniforms: Vec::new(),
            state: Default::default(),
            region_count: baked.region_count,
            width: 1.0,
            height: 1.0,
            paint_margin: 0.0,
            animates: false, arrays: Vec::new(),
        });

        // Same theme the shader was baked against: nothing to re-emit.
        assert!(!super::recompile_theme_dependent_sdf_shaders());

        let mut theme = theme::current();
        theme.accent = Color::from_hex(0x01, 0x02, 0x03);
        theme::set_current(theme);

        assert!(super::recompile_theme_dependent_sdf_shaders());
        let def = sdf_widget_def("theme-recompile-probe").unwrap();
        assert_ne!(def.shader_source, baked.shader_source);

        // Guarded by theme generation: a second pass is a no-op.
        assert!(!super::recompile_theme_dependent_sdf_shaders());
    }

    #[test]
    fn a_builtin_face_compiles_without_the_box_clip_mask() {
        let mut runtime = super::Runtime::new();
        runtime
            .eval_str(
                "(defwidget knob-face :width 2 :height 2 :shader :accent)
                 (defwidget not-a-face :width 2 :height 2 :shader :accent)",
            )
            .unwrap();
        let clips = |name: &str| sdf_widget_def(name).unwrap().shader_source.contains("box_d");
        assert!(!clips("knob-face"));
        assert!(clips("not-a-face"));

        // A theme change re-emits it the same way.
        super::recompile_theme_dependent_sdf_shaders();
        let mut theme = theme::current();
        theme.accent = Color::from_hex(0x04, 0x05, 0x06);
        theme::set_current(theme);
        assert!(super::recompile_theme_dependent_sdf_shaders());
        assert!(!clips("knob-face"));
        assert!(clips("not-a-face"));
    }

    #[test]
    fn a_slot_widget_is_inlined_where_shaders_read_the_slot() {
        let mut runtime = super::Runtime::new();
        runtime
            .eval_str(
                "(defwidget splice-face :width 2 :height 2
                   :shader (mix (rgba 0 0 0 0) :widget-knob-filled 1.0))
                 (defwidget splice-brass :width 2 :height 2
                   :shader (mix (rgba 0.123 0.456 0.789 1.0) slot-color 0.5))
                 (defwidget splice-seeded :width 2 :height 2 :state (seed)
                   :shader (rgba seed 0.0 0.0 1.0))
                 (defwidget splice-self :width 2 :height 2
                   :shader (mix :widget-knob-filled (rgba 0.321 0.0 0.0 1.0) 0.5))",
            )
            .unwrap();
        let source = || sdf_widget_def("splice-face").unwrap().shader_source.clone();
        let use_slot = |widget: &str| {
            theme::set_slot_widget_overrides([("widget-knob-filled".to_string(), widget.to_string())]);
            super::recompile_theme_dependent_sdf_shaders();
        };
        super::recompile_theme_dependent_sdf_shaders();
        let plain = source();

        use_slot("splice-brass");
        assert!(source().contains("0.123"), "the slot's widget is inlined");

        // A widget that takes state has nothing to read it from here.
        use_slot("splice-seeded");
        assert_eq!(source(), plain);

        // One that reads its own slot gets the colour there, not itself.
        use_slot("splice-self");
        assert!(source().contains("0.321"));

        // Redefining the widget in use re-emits the shaders inlining it.
        runtime
            .eval_str(
                "(defwidget splice-self :width 2 :height 2
                   :shader (rgba 0.654 0.0 0.0 1.0))",
            )
            .unwrap();
        assert!(super::recompile_theme_dependent_sdf_shaders());
        assert!(source().contains("0.654"));

        theme::set_slot_widget_overrides(std::iter::empty());
        super::recompile_theme_dependent_sdf_shaders();
        assert_eq!(source(), plain);
    }
}

#[cfg(test)]
mod observer_tests {
    use super::*;

    #[test]
    fn pathless_transactional_eval_of_an_override_rerenders_the_dependent_buffer() {
        let mut runtime = Runtime::new();
        let owner = std::env::temp_dir().join(format!(
            "eseqlisp-pathless-override-owner-{}.lisp",
            std::process::id()
        ));
        let factory = "(module test.factory)\n\
             (def grid () (label \"factory-grid\"))\n\
             (def strip () (subtree :key \"strip\" (grid)))\n\
             (effect-buffer \"*m*\" (strip))";
        let report = runtime.eval_source_transactional(Some(owner), factory, Vec::new());
        assert!(report.success, "{:?}", report.diagnostics);
        runtime.take_pending_buffer_widget_trees();

        // *scratch*: no path, so the module graph never sees this source.
        let report = runtime.eval_source_transactional(
            None,
            "(module test.user)\n(override test.factory/grid (lambda () (label \"override-grid\")))",
            Vec::new(),
        );
        assert!(report.success, "{:?}", report.diagnostics);
        assert!(
            report.changed_symbols.iter().any(|s| s == "test.factory/grid"),
            "override target must count as changed: {:?}",
            report.changed_symbols
        );
        assert!(
            report.rerendered_roots.iter().any(|r| r.contains("*m*")),
            "dependent buffer must rerender: {:?}",
            report.rerendered_roots
        );
        let text = pending_tree_text(&mut runtime);
        assert!(text.contains("override-grid"), "{text}");
    }

    /// Every widget tree the runtime has published since the last take.
    fn pending_tree_text(runtime: &mut Runtime) -> String {
        runtime
            .take_pending_buffer_widget_trees()
            .iter()
            .map(|t| match t {
                crate::vm::PendingUiUpdate::FullTree(p) => format!("{:?}", p.tree),
                crate::vm::PendingUiUpdate::ReplaceSubtree { tree, .. } => format!("{tree:?}"),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_restyle_redraws_its_part_wherever_it_is_built() {
        let mut runtime = Runtime::new();
        let owner = std::env::temp_dir()
            .join(format!("eseqlisp-restyle-owner-{}.lisp", std::process::id()));
        // The part is built inside a subtree, which an override of the
        // function that returns it could not reach.
        let factory = "(module test.factory)\n\
             (def strip () (subtree :key \"strip\" (label \"factory-plate\" :part \"test/plate\")))\n\
             (effect-buffer \"*m*\" (strip))";
        let report = runtime.eval_source_transactional(Some(owner), factory, Vec::new());
        assert!(report.success, "{:?}", report.diagnostics);
        runtime.take_pending_buffer_widget_trees();

        let report = runtime.eval_source_transactional(
            None,
            "(module test.pkg)\n(restyle \"test/plate\" (lambda (n) (merge n :text \"restyled-plate\")))",
            Vec::new(),
        );
        assert!(report.success, "{:?}", report.diagnostics);
        // The buffer that built the part redraws with it restyled.
        let text = pending_tree_text(&mut runtime);
        assert!(text.contains("restyled-plate"), "{text}");
        assert!(!text.contains("factory-plate"), "{text}");

        // Detaching the package draws the part as the factory builds it.
        runtime.vm.remove_module_overrides("test.pkg");
        runtime.vm.rerender_dirty_effects().unwrap();
        runtime.flush_widget_trees();
        let text = pending_tree_text(&mut runtime);
        assert!(text.contains("factory-plate"), "{text}");
    }

    #[test]
    fn a_failing_restyle_is_quarantined_and_a_self_building_one_terminates() {
        let mut runtime = Runtime::new();
        let text_of = |runtime: &mut Runtime, src: &str| match runtime.eval_str(src).unwrap() {
            Some(Value::Map(map)) => format!("{:?}", map.get("text").map(|cell| cell.borrow().clone())),
            other => panic!("expected a widget, got {other:?}"),
        };
        runtime
            .eval_str(
                "(module test.pkg)
                 (restyle \"test/nested\" (lambda (n) (box (label \"inner\" :part \"test/nested\"))))
                 (restyle \"test/broken\" (lambda (n) (car 1)))",
            )
            .unwrap();
        // Building its own part inside the restyle gets the part as built.
        let nested = runtime.eval_str("(label \"outer\" :part \"test/nested\")").unwrap();
        assert!(format!("{nested:?}").contains("inner"), "{nested:?}");
        // A restyle that throws leaves the part as built, now and after.
        assert!(text_of(&mut runtime, "(label \"as-built\" :part \"test/broken\")").contains("as-built"));
        assert!(text_of(&mut runtime, "(label \"again\" :part \"test/broken\")").contains("again"));
        let parts = format!("{:?}", runtime.eval_str("(parts)").unwrap());
        assert!(parts.contains("test/nested") && parts.contains("test/broken"), "{parts}");
    }

    #[test]
    fn resubscribed_reader_observes_return_to_value_before_unobserved_write() {
        for (read, indexed) in [("INPUT.value", false), ("(nth INPUT.value 0)", true)]
        {
            let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let writes = seen.clone();
            let mut runtime = Runtime::new();
            let initial = if indexed {
                Value::List(vec![std::rc::Rc::new(std::cell::RefCell::new(Value::Number(1.0)))])
            } else { Value::Number(1.0) };
            runtime.register_reactive("INPUT", vec![("value", initial)], false);
            runtime.register_native("record-value", move |args, _| {
                writes.borrow_mut().push(args[0].clone());
                Ok(Value::Nil)
            });
            runtime.eval_str(&format!(
                "(defstate visible true) (observe (if visible (record-value {read}) nil))"
            )).unwrap();
            assert!(runtime.has_live_reactive_consumers("INPUT", "value"), "nonvisual observers demand host data: {read}");
            runtime.eval_str("(set! visible false)").unwrap();
            assert!(!runtime.vm.has_reactive_subscribers("INPUT", "value"));
            assert!(!runtime.has_live_reactive_consumers("INPUT", "value"));
            if indexed { runtime.set_reactive_list_index("INPUT", "value", 0, Value::Number(2.0)); }
            else { runtime.set_reactive("INPUT", "value", Value::Number(2.0)); }
            runtime.run_reactive_cycle();
            runtime.eval_str("(set! visible true)").unwrap();
            assert!(runtime.has_live_reactive_consumers("INPUT", "value"));
            if indexed { runtime.set_reactive_list_index("INPUT", "value", 0, Value::Number(1.0)); }
            else { runtime.set_reactive("INPUT", "value", Value::Number(1.0)); }
            runtime.run_reactive_cycle();
            assert_eq!(*seen.borrow(), vec![Value::Number(1.0), Value::Number(2.0), Value::Number(1.0)], "{read}");
        }
    }

    /// A host kind field the host pushes (no reactive registry write) still
    /// re-runs an observer that read it at the next reactive cycle.
    #[test]
    fn a_host_pushed_kind_field_reruns_its_observer_in_the_next_cycle() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let writes = seen.clone();
        let mut runtime = Runtime::new();
        runtime.register_native("record-value", move |args, _| {
            writes.borrow_mut().push(args[0].clone());
            Ok(Value::Nil)
        });
        runtime
            .eval_str(
                "(def-kind probe :key () :host ((n :number))) (observe (record-value probe.n))",
            )
            .unwrap();
        let probe = runtime.singleton_instance("scratch:probe").expect("probe");
        runtime
            .set_instance_field(probe, "n", Value::Number(2.0))
            .unwrap();
        runtime.run_reactive_cycle();
        assert_eq!(*seen.borrow(), vec![Value::Number(0.0), Value::Number(2.0)]);
    }

    /// An observer whose run fails clears its dirty bit: it does not re-run
    /// (or keep forcing reactive cycles) until an input it read changes.
    #[test]
    fn a_failing_observer_waits_for_an_input_change_before_rerunning() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let writes = seen.clone();
        let mut runtime = Runtime::new();
        runtime.register_native("record-or-fail", move |args, _| {
            writes.borrow_mut().push(args[0].clone());
            if args[0] == Value::Number(1.0) {
                Err("boom".to_string())
            } else {
                Ok(Value::Nil)
            }
        });
        runtime
            .eval_str(
                "(def-kind probe :key () :host ((n :number))) (observe (record-or-fail probe.n))",
            )
            .unwrap();
        let probe = runtime.singleton_instance("scratch:probe").expect("probe");
        runtime
            .set_instance_field(probe, "n", Value::Number(1.0))
            .unwrap();
        assert!(runtime.has_pending_visible_effect_work());
        runtime.run_reactive_cycle();
        assert!(
            !runtime.has_pending_visible_effect_work(),
            "a failed observer must not keep forcing cycles"
        );
        runtime.run_reactive_cycle();
        assert_eq!(*seen.borrow(), vec![Value::Number(0.0), Value::Number(1.0)]);
        runtime
            .set_instance_field(probe, "n", Value::Number(2.0))
            .unwrap();
        runtime.run_reactive_cycle();
        assert_eq!(
            *seen.borrow(),
            vec![Value::Number(0.0), Value::Number(1.0), Value::Number(2.0)]
        );
    }

    /// A buffer effect (not only observers and named buffers) dirtied by a
    /// host-pushed kind field runs in the next reactive cycle.
    #[test]
    fn a_host_pushed_kind_field_reruns_a_buffer_effect_in_the_next_cycle() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let writes = seen.clone();
        let mut runtime = Runtime::new();
        runtime.register_native("record-value", move |args, _| {
            writes.borrow_mut().push(args[0].clone());
            Ok(Value::Nil)
        });
        runtime
            .eval_str(
                "(def-kind probe :key () :host ((n :number))) (effect (record-value probe.n))",
            )
            .unwrap();
        let probe = runtime.singleton_instance("scratch:probe").expect("probe");
        runtime
            .set_instance_field(probe, "n", Value::Number(2.0))
            .unwrap();
        assert!(runtime.has_pending_visible_effect_work());
        runtime.run_reactive_cycle();
        assert_eq!(*seen.borrow(), vec![Value::Number(0.0), Value::Number(2.0)]);
    }

    #[test]
    fn observer_tracks_changes_without_emitting_or_overwriting_widget_trees() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let writes = seen.clone();
        let mut runtime = Runtime::new();
        runtime.register_native("observer-sink", move |args, _| {
            writes.borrow_mut().push(args[0].clone());
            Ok(Value::Nil)
        });
        runtime.eval_str(r#"
            (defstate observer-input 1)
            (effect-buffer "*view*" (box :width 10 :height 2))
        "#).unwrap();
        assert!(!runtime.take_pending_buffer_widget_trees().is_empty());
        runtime.eval_str(r#"
            (observe
              (observer-sink observer-input)
              (box :width 99 :height 99))
        "#).unwrap();
        assert_eq!(seen.borrow().len(), 1);
        assert!(runtime.take_pending_buffer_widget_trees().is_empty());
        runtime.set_hidden_effect_buffer_names(["*view*".to_string()].into_iter().collect());
        runtime.eval_str("(set! observer-input 2)").unwrap();
        runtime.run_reactive_cycle();
        assert_eq!(seen.borrow().len(), 2);
        assert!(matches!(seen.borrow()[1], Value::Number(2.0)));
        assert!(runtime.take_pending_buffer_widget_trees().is_empty());
    }

    #[test]
    fn a_module_definitions_comment_documents_it_for_describe() {
        let mut runtime = Runtime::new();
        let source = "(module doc.demo)\n(export menu-of)\n\n;; The menu for m.\n(def menu-of (m) m)\n";
        runtime.eval_source_at_path(std::path::PathBuf::from("/virtual/doc/demo.lisp"), source).unwrap();
        let meta = runtime.completion_metadata_for("doc.demo/menu-of").expect("documented");
        assert_eq!((meta.signature.as_str(), meta.docs.as_str()), ("(menu-of m)", "The menu for m."));
    }

    #[test]
    fn a_view_that_throws_is_kept_for_the_host_even_when_its_eval_error_is_dropped() {
        let mut runtime = Runtime::new();
        runtime
            .eval_str("(defstate broken 0)\n(effect-buffer \"*view*\" (if (> broken 0) (undefined-widget-call) (label \"ok\")))")
            .unwrap();
        runtime.run_reactive_cycle();
        assert!(runtime.take_reactive_errors().is_empty());
        // The dirty effect runs after this eval; a host that drops the
        // eval's result still learns why the view stopped drawing.
        let _ = runtime.eval_str("(set! broken 1)");
        runtime.run_reactive_cycle();
        let errors = runtime.take_reactive_errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("UnknownVariable(\"undefined-widget-call\")"), "{errors:?}");
        assert!(runtime.take_reactive_errors().is_empty(), "taking drains");
    }
}
