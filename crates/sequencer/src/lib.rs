#![allow(
    dead_code,
    private_interfaces,
    unused_variables,
    clippy::arc_with_non_send_sync,
    clippy::bool_to_int_with_if,
    clippy::collapsible_else_if,
    clippy::collapsible_if,
    clippy::declare_interior_mutable_const,
    clippy::empty_line_after_doc_comments,
    clippy::excessive_precision,
    clippy::filter_map_bool_then,
    clippy::if_same_then_else,
    clippy::inspect_for_each,
    clippy::int_plus_one,
    clippy::io_other_error,
    clippy::items_after_test_module,
    clippy::len_without_is_empty,
    clippy::manual_clamp,
    clippy::manual_ignore_case_cmp,
    clippy::manual_is_multiple_of,
    clippy::manual_memcpy,
    clippy::manual_ok_err,
    clippy::manual_range_contains,
    clippy::map_flatten,
    clippy::missing_safety_doc,
    clippy::needless_borrows_for_generic_args,
    clippy::needless_range_loop,
    clippy::needless_return,
    clippy::new_without_default,
    clippy::not_unsafe_ptr_arg_deref,
    clippy::result_large_err,
    clippy::single_match,
    clippy::single_element_loop,
    clippy::too_many_arguments,
    clippy::transmute_ptr_to_ptr,
    clippy::missing_transmute_annotations,
    clippy::borrow_deref_ref,
    clippy::type_complexity,
    clippy::useless_conversion,
    clippy::useless_format
)]

/// Stack budget for threads that compile the checked-in ESeqLisp UI or carry
/// scheduler event snapshots in debug builds.
///
/// LLDB investigation for eseq-4tl found the limiting chain in recursive
/// `Compiler::compile_expression` traversal of nested `if`/`let`/function
/// forms. `Expression::clone` is now iterative, but compiler traversal remains
/// recursive (eseq-4tl.1). Release builds fit the platform stack; debug frames
/// need this explicit budget until that traversal is made iterative.
pub const REQUIRED_THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;

#[cfg(any(test, feature = "audio-heap-audit"))]
pub mod heap_audit;
#[cfg(test)]
use heap_audit as test_alloc;

#[allow(dead_code)]
pub mod agent;
pub mod analysis;
pub mod app_paths;
pub mod authoring_kit;
pub mod audio;
pub use audio::{audiograph, engine};
pub mod audio_tap;
pub mod audio_input;
pub mod audio_track;
pub mod combo_values;
pub mod crash;
pub mod custom_ui_codegen;
pub mod groove;
#[allow(dead_code)]
pub mod effects;
pub mod explorer;
pub mod factory_promote;
pub mod instrument_tags;
pub mod instruments;
pub mod learn_job;
#[allow(dead_code)]
pub mod lisp_host;
pub mod macro_engine;
pub mod midi_input;
pub mod mix_analysis;
pub mod mixer_control;
pub mod mixer_volume;
pub mod modal_fe;
pub mod neural;
pub mod pad_role;
pub mod patch_fork;
pub mod paths;
pub mod plock_variants;
pub mod plugin_export;
pub mod project;
pub mod quantize;
pub mod quantized_launch;
pub mod record_quantize;
pub mod recorder;
pub mod bounce;
pub mod runtime;
// Path-compat re-exports: the runtime engines moved into `runtime/` but keep
// their historical `crate::<name>::` / `sequencer::<name>::` paths.
pub use runtime::{accumulator, generator, graph, process};
pub mod package_export;
pub mod package_install;
pub mod package_samples;
pub mod import_plan;
pub mod library_move;
pub mod sample_db;
pub mod sample_import;
pub mod sample_manifest;
pub mod stem_jobs;
pub mod scale;
mod scheduler;
pub use scheduler::scheduled_event;
#[allow(dead_code)]
pub mod sequencer;
pub mod sound_glyph;
pub mod track_color;
pub mod app;
pub mod delta_glyph;

pub mod recent_projects;
