mod agent_edit;
mod alignment;
mod comment;
mod assets;
mod connect;
mod display;
mod emit;
mod encapsulate;
mod generate;
mod geometry;
mod graph_payload;
mod inspector;
mod interaction;
mod jev;
mod layout;
mod lisp;
mod metrics;
mod model;
mod project;
mod preview;
mod probe;
mod render;
mod shapes;
mod sidecar;
mod state;
#[cfg(test)]
mod tests;
mod text;
mod text_metrics;
mod ties;
mod writeback;

pub use inspector::{
    NodeTextParts, OperatorDocs, PortDocs, format_node_text, operator_attribute_names,
    operator_documentation, parse_node_text,
    SelectedCable, selected_cable_for_path, selected_node_shapes_for_path,
    selected_nodes_for_path, set_inspected_node_texts, set_node_text_attribute, shape_label,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use crate::defmacro_library::{DefmacroLibrary, DefmacroPackage};
use crate::ui::platform::has_primary_shortcut_modifier;

pub(crate) use state::patcher_state_key;
pub use agent_edit::{
    AgentPatchEditReport, edit_live_patch_for_agent, read_live_patch_for_agent,
};
pub use assets::{
    PatcherAssetSidebarEntry, asset_sidebar_entries, register_asset_source_root, set_asset_roots,
};
pub(crate) use assets::{resolve_asset_reference, resolve_registered_asset_reference};
#[cfg(test)]
pub(crate) use assets::resolve_asset_reference_with_fallback_roots;
pub use connect::{PatcherConnectOp, PatcherConnectReport};
pub use jev::{
    JEV_API_KEY_ENV, JevSuggestionRequest, jev_api_key, jev_suggestion_wanted,
    jev_suggestions_enabled, resolve_jev_suggestions, take_jev_suggestion_requests,
};
pub use preview::{PatcherPreviewRequest, PreparedPatcherPreview};
pub use shapes::{
    BindingShape, BindingShapeKind, CompileShapesReport, FailedForm, FailedNode,
    PatcherEmissionBindings, cable_shape, clear_compile_shapes_for_path, connection_shape,
    failed_compile_node, node_output_shape, set_compile_shapes_for_path,
    unlocated_compile_failure,
};
use preview::patcher_preview_payload;
pub use lisp::{parse_patch_source, parse_patch_source_with_library};
pub use model::{
    ArgSource, ArgValue, AttributeSource, BindingId, BindingKind, BindingTarget, CableSegmentInfo,
    CableTie,
    CallSourceShape, ConnectionKind, ConnectionSource, ConnectionSourceTarget, ExprPath,
    ExprPathSegment, MacroOrigin,
    MacroPatch, NodeKind, NodeSource, Patch, PatchConnection, PatchNode, PatcherIntent,
    SourceArgValue, SourceExprId, SourceFormId, SourceOwner, SourceScopeId,
};

pub fn emit_patch_writeback_source(source: &str, intent: PatcherIntent) -> Result<String, String> {
    let state = state::PatcherInteractionState::default();
    generate_source_for_state(source, intent, &state).map(|generated| generated.source)
}

/// Parse `source`, overlay the interaction state, and regenerate the full
/// canonical dsp.lisp from the resulting model (docs/patch-vs-code-editor-spec.md §4.2).
fn generate_source_for_state(
    source: &str,
    intent: PatcherIntent,
    state: &state::PatcherInteractionState,
) -> Result<generate::GeneratedPatchSource, String> {
    let root_patch = parse_source_with_default_library(source, intent)?;
    let visible = sidecar::root_patch_with_interaction(&root_patch, state);
    generate::generate_patch_source(&visible, intent)
}

/// §4.5 error surface: an agentic result that the projector cannot fully
/// represent is refused with a pointer at the eject path.
fn agentic_unprojectable_error(detail: impl AsRef<str>) -> String {
    format!(
        "agent result contains code the patch editor can't represent ({}); use \"Eject to code\" to accept it as text",
        detail.as_ref()
    )
}

pub fn emitted_source_buffer_name(path: &str) -> String {
    format!("*patcher-emitted:{path}*")
}

pub fn emitted_source_path_from_buffer_name(name: &str) -> Option<String> {
    name.strip_prefix("*patcher-emitted:")
        .and_then(|path| path.strip_suffix('*'))
        .map(str::to_string)
}

/// Editor-surface decision for an existing instrument/effect
/// (docs/patch-vs-code-editor-spec.md §3.2): the patch editor opens only for
/// patch-authored content — an `authored` layout sidecar AND source the
/// projector can represent without code islands. Everything else (agent- or
/// hand-written code, all pre-`authored` sidecars) gets the code editor.
pub fn source_opens_in_patch_editor(
    source_path: &Path,
    source: &str,
    intent: PatcherIntent,
) -> bool {
    if !sidecar::sidecar_is_authored(source_path) {
        return false;
    }
    let parsed = match crate::defmacro_library::default_library_root() {
        Some(root) => {
            let (_, library) = cached_defmacro_library(&root);
            parse_patch_source_with_library(source, intent, &library)
        }
        None => parse_patch_source(source, intent),
    };
    let Ok(patch) = parsed else {
        return false;
    };
    patch_is_fully_projectable(&patch)
}

/// Promotion ("Open as patch", spec §3.3): verify the source is fully
/// projectable and stamp an `authored: true` v2 layout sidecar next to it,
/// materializing default layout (or reusing any pre-existing sidecar layout).
/// Returns the projector diagnostics when the source contains code islands.
pub fn promote_source_to_patch(
    source_path: &Path,
    source: &str,
    intent: PatcherIntent,
) -> Result<(), String> {
    let mut patch = project_for_promotion(source, intent)?;
    sidecar::apply_or_materialize(source_path, &mut patch)?;
    sidecar::write_authored_layout(source_path, &patch)
}

/// Eject ("Eject to code", spec §3.4): flip the sidecar's `authored` flag to
/// false while keeping layout data for later re-promotion. The canonical
/// generated source is already on disk for patch-authored items, so no source
/// rewrite is needed.
pub fn eject_patch_authored_sidecar(source_path: &Path) -> Result<(), String> {
    sidecar::set_sidecar_authored(source_path, false)
}

/// Code-surface Save of edited code: demote an authored sidecar to code
/// (layout kept for re-promotion). A missing or already-ejected sidecar is
/// left untouched, so plain code saves never rewrite it.
pub fn demote_authored_sidecar(source_path: &Path) -> Result<(), String> {
    if !sidecar::sidecar_is_authored(source_path) {
        return Ok(());
    }
    sidecar::set_sidecar_authored(source_path, false)
}

thread_local! {
    /// Patch models the editor's Code → Patch switch staged for a path. The
    /// switch is a view change, not a save: the patcher loads its base model
    /// from here instead of from disk until the next reset or save rebase.
    static STAGED_PATCHES: RefCell<HashMap<PathBuf, (u64, std::sync::Arc<Patch>)>> =
        RefCell::new(HashMap::new());
    static NEXT_PATCH_LOAD_VERSION: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

fn next_patch_load_version() -> u64 {
    NEXT_PATCH_LOAD_VERSION.with(|cell| {
        let v = cell.get();
        cell.set(v.wrapping_add(1).max(1));
        v
    })
}

fn staged_patch_for_path_versioned(path: &Path) -> Option<(u64, std::sync::Arc<Patch>)> {
    STAGED_PATCHES.with(|staged| {
        staged
            .borrow()
            .get(path)
            .map(|(ver, patch)| (*ver, std::sync::Arc::clone(patch)))
    })
}

fn clear_staged_patch_for_path(path: &Path) {
    STAGED_PATCHES.with(|staged| staged.borrow_mut().remove(path));
}

/// The in-memory Code → Patch switch: build the patch editor's model for
/// `source` and stage it as the base the patcher at `source_path` opens on,
/// writing nothing to disk. Returns the authored layout JSON for the host to
/// persist on the next explicit Save.
///
/// `layout` is the patch editor's layout JSON from before the switch to code.
/// When `source_unchanged` (the code buffer still holds exactly the source
/// that layout's model generated) its graph payload IS the model: reparsing
/// would turn every summing inlet into a fresh `(+ …)` node and every inline
/// literal into a constant node, all auto-laid-out. Edited code has to be
/// projected, and then the layout only contributes positions by node id.
pub fn stage_promoted_patch(
    source_path: &Path,
    source: &str,
    layout: Option<&str>,
    source_unchanged: bool,
    intent: PatcherIntent,
) -> Result<String, String> {
    let from_payload = layout
        .filter(|_| source_unchanged)
        .and_then(sidecar::patch_from_layout_json)
        .map(|patch| resolve_payload_patch(patch, intent));
    let patch = match from_payload {
        Some(patch) => patch,
        None => {
            let mut patch = project_for_promotion(source, intent)?;
            // Positions are best effort, as on any projecting open.
            if let Some(Err(error)) = layout
                .map(|layout| sidecar::apply_layout_json(layout, "editor layout", &mut patch))
            {
                eprintln!("patcher layout ignored for '{}': {error}", source_path.display());
            }
            patch
        }
    };
    let layout =
        sidecar::current_layout_json(&patch, &state::PatcherInteractionState::default())?;
    let version = next_patch_load_version();
    STAGED_PATCHES.with(|staged| {
        staged
            .borrow_mut()
            .insert(source_path.to_path_buf(), (version, std::sync::Arc::new(patch)));
    });
    Ok(layout)
}

pub(super) fn parse_source_with_default_library(
    source: &str,
    intent: PatcherIntent,
) -> Result<Patch, String> {
    match crate::defmacro_library::default_library_root() {
        Some(root) => {
            let (_, library) = cached_defmacro_library(&root);
            parse_patch_source_with_library(source, intent, &library)
        }
        None => parse_patch_source(source, intent),
    }
}

/// Promotion: turn each anonymous `(+ …)` that feeds one inlet back into
/// several cables on that inlet. That is how the generator spells a summing
/// inlet, and projecting it literally puts a `+` box nobody drew on the
/// canvas. An authored inline `+` collapses the same way (deliberately — the
/// cables read cleaner); a named `(def sum (+ …))` keeps its node.
pub(super) fn collapse_inline_sums(patch: &mut Patch) {
    loop {
        let candidate = patch.nodes.iter().find_map(|node| {
            let anonymous = matches!(
                node.source.as_ref().map(|source| &source.owner),
                Some(SourceOwner::NestedExpr { .. })
            );
            if node.op != "+" || node.kind != NodeKind::Builtin || !anonymous || node.args.len() < 2 {
                return None;
            }
            if node.args.iter().any(|arg| matches!(arg, ArgValue::Literal(_))) {
                return None;
            }
            let mut outgoing = patch.connections.iter().filter(|edge| edge.from_node == node.id);
            let out = outgoing.next()?;
            if outgoing.next().is_some()
                || out.kind != ConnectionKind::Forward
                || out.presentation != model::InputPresentation::Cable
            {
                return None;
            }
            // Every term must arrive as plain cables (several already sum,
            // e.g. once a nested `+` feeding this one has collapsed).
            let all_cabled = (0..node.args.len()).all(|slot| {
                let mut terms = patch
                    .connections
                    .iter()
                    .filter(|edge| edge.to_node == node.id && edge.to_input == slot)
                    .peekable();
                terms.peek().is_some()
                    && terms.all(|edge| edge.presentation == model::InputPresentation::Cable)
            });
            all_cabled.then(|| (node.id.clone(), out.to_node.clone(), out.to_input))
        });
        let Some((sum_id, to_node, to_input)) = candidate else {
            break;
        };
        patch.connections.retain(|edge| edge.from_node != sum_id);
        for edge in &mut patch.connections {
            if edge.to_node == sum_id {
                edge.to_node = to_node.clone();
                edge.to_input = to_input;
                // It pointed into the `+` call's argument list.
                edge.source = None;
            }
        }
        patch.nodes.retain(|node| node.id != sum_id);
    }
    for macro_patch in &mut patch.macros {
        if macro_patch.origin == MacroOrigin::Local {
            collapse_inline_sums(&mut macro_patch.patch);
        }
    }
}

/// Project `source` for the patch editor, refusing code islands with the
/// projector diagnostics, and fold summing inlets back into cables.
fn project_for_promotion(source: &str, intent: PatcherIntent) -> Result<Patch, String> {
    let mut patch = parse_source_with_default_library(source, intent)?;
    if !patch_is_fully_projectable(&patch) {
        let mut diagnostics = patch.diagnostics.clone();
        for macro_patch in &patch.macros {
            diagnostics.extend(macro_patch.patch.diagnostics.iter().cloned());
        }
        if diagnostics.is_empty() {
            diagnostics.push("source contains code the patch editor cannot represent".to_string());
        }
        return Err(format!("Cannot open as patch: {}", diagnostics.join("; ")));
    }
    collapse_inline_sums(&mut patch);
    Ok(patch)
}

pub(super) fn patch_is_fully_projectable(patch: &Patch) -> bool {
    patch.diagnostics.is_empty()
        && !patch
            .nodes
            .iter()
            .any(|node| node.kind == NodeKind::CodeIsland)
        && patch.macros.iter().all(|macro_patch| {
            macro_patch.patch.diagnostics.is_empty()
                && !macro_patch
                    .patch
                    .nodes
                    .iter()
                    .any(|node| node.kind == NodeKind::CodeIsland)
        })
}

pub struct EmittedSourceBufferSnapshot {
    pub path: String,
    pub buffer_name: String,
    pub source: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MacroLibraryActionKind {
    SaveToLibrary,
    Fork,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveMacroLibraryAction {
    pub macro_name: String,
    pub kind: MacroLibraryActionKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacroLibraryActionResult {
    pub macro_name: String,
    pub kind: MacroLibraryActionKind,
    pub source: String,
    pub layout: String,
}

pub fn emitted_source_buffer_snapshot(
    node: &crate::layout::LayoutNode,
) -> Result<EmittedSourceBufferSnapshot, String> {
    if node.widget_type != "patcher" {
        return Err("focused widget is not a patcher".to_string());
    }
    let payload = patcher_writeback_payload(node);
    let Value::Map(map) = payload else {
        return Err("patcher did not produce a writeback payload".to_string());
    };
    let status = map.get("status").and_then(|value| match &*value.borrow() {
        Value::Keyword(status) | Value::String(status) => Some(status.clone()),
        _ => None,
    });
    if status.as_deref() != Some("valid") {
        let diagnostic = map
            .get("diagnostic")
            .and_then(|value| match &*value.borrow() {
                Value::String(diagnostic) => Some(diagnostic.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "patcher emitted source is invalid".to_string());
        return Err(diagnostic);
    }
    let path = map
        .get("path")
        .and_then(|value| match &*value.borrow() {
            Value::String(path) if !path.is_empty() => Some(path.clone()),
            _ => None,
        })
        .ok_or_else(|| "patcher emitted source payload did not include a path".to_string())?;
    let source = map
        .get("source")
        .and_then(|value| match &*value.borrow() {
            Value::String(source) => Some(source.clone()),
            _ => None,
        })
        .ok_or_else(|| "patcher emitted source payload did not include source".to_string())?;
    Ok(EmittedSourceBufferSnapshot {
        buffer_name: emitted_source_buffer_name(&path),
        path,
        source,
    })
}

pub(crate) fn patcher_has_selected_cable(node: &crate::layout::LayoutNode) -> bool {
    if node.widget_type != "patcher" {
        return false;
    }
    let interaction = state::get_patcher_interaction_state(state::patcher_state_key(node));
    interaction.text_edit.is_none() && interaction.selected_cable.is_some()
}

pub(crate) fn patcher_agentic_bubble_count(node: &crate::layout::LayoutNode) -> usize {
    if node.widget_type != "patcher" {
        return 0;
    }
    state::get_patcher_interaction_state(state::patcher_state_key(node))
        .agentic_bubbles
        .len()
}

#[cfg(test)]
pub(crate) fn select_first_patcher_cable_for_test(
    node: &crate::layout::LayoutNode,
) -> Option<String> {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return None;
    };
    let key = state::patcher_state_key(node);
    let mut interaction = state::get_patcher_interaction_state(key);
    let patch = active_patcher_patch(&root_patch, &interaction);
    let selected = patch.connections.first().map(state::source_connection_id)?;
    interaction.selected_cable = Some(selected.clone());
    state::set_patcher_interaction_state(key, interaction);
    Some(selected)
}

#[cfg(test)]
pub(crate) fn selected_patcher_cable_is_segmented_for_test(
    node: &crate::layout::LayoutNode,
) -> Option<bool> {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return None;
    };
    let key = state::patcher_state_key(node);
    let interaction = state::get_patcher_interaction_state(key);
    let selected = interaction.selected_cable.as_deref()?;
    let patch = active_patcher_patch(&root_patch, &interaction);
    let patch =
        patch_with_interaction_state(patch, &interaction, &active_patcher_view_key(&interaction));
    patch
        .connections
        .iter()
        .find(|connection| state::source_connection_id(connection) == selected)
        .map(|connection| {
            connection
                .segment
                .as_ref()
                .is_some_and(|segment| segment.is_segmented)
        })
}

#[cfg(test)]
pub(crate) fn select_first_patcher_node_for_test(
    node: &crate::layout::LayoutNode,
) -> Option<String> {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return None;
    };
    let key = state::patcher_state_key(node);
    let mut interaction = state::get_patcher_interaction_state(key);
    let patch = active_patcher_patch(&root_patch, &interaction);
    let selected = patch.nodes.first().map(|patch_node| patch_node.id.clone())?;
    interaction.selected_nodes.clear();
    interaction.selected_nodes.insert(selected.clone());
    interaction.selected_cable = None;
    state::set_patcher_interaction_state(key, interaction);
    Some(selected)
}

/// Nodes the patcher currently shows at its active view level, interaction
/// edits (pastes, deletions) included.
#[cfg(test)]
pub(crate) fn patcher_visible_node_count_for_test(node: &crate::layout::LayoutNode) -> usize {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return 0;
    };
    let interaction = state::get_patcher_interaction_state(state::patcher_state_key(node));
    let view_key = active_patcher_view_key(&interaction);
    let patch = active_patcher_patch(&root_patch, &interaction);
    let patch = patch_with_interaction_state(patch, &interaction, &view_key);
    state::ordered_patch_nodes(&patch, &interaction, &view_key).len()
}

/// Put a settled agentic bubble showing an error on the patcher.
#[cfg(test)]
pub(crate) fn show_agentic_error_bubble_for_test(node: &crate::layout::LayoutNode) -> String {
    let key = state::patcher_state_key(node);
    let mut interaction = state::get_patcher_interaction_state(key);
    let bubble_id = allocate_agentic_bubble(&mut interaction, (2.0, 3.0));
    let bubble = interaction
        .agentic_bubbles
        .get_mut(&bubble_id)
        .expect("allocated bubble");
    bubble.state = AgenticBubbleState::Error {
        summary: "the agent failed".to_string(),
        raw_output: String::new(),
        failed_at: Instant::now(),
    };
    bubble.created_at = Instant::now() - std::time::Duration::from_secs(5);
    state::set_patcher_interaction_state(key, interaction);
    bubble_id
}

#[cfg(test)]
pub(crate) fn patcher_agentic_bubble_dismissed_for_test(
    node: &crate::layout::LayoutNode,
    bubble_id: &str,
) -> Option<bool> {
    state::get_patcher_interaction_state(state::patcher_state_key(node))
        .agentic_bubbles
        .get(bubble_id)
        .map(|bubble| bubble.is_dismissed())
}

pub fn reset_patcher_state_for_path(path: impl AsRef<std::path::Path>, intent: PatcherIntent) {
    let path = path.as_ref();
    let path_string = path.to_string_lossy().to_string();
    let intent = match intent {
        PatcherIntent::Instrument => "instrument",
        PatcherIntent::Effect => "effect",
    };
    let props = HashMap::from([
        ("path".to_string(), Value::String(path_string)),
        ("intent".to_string(), Value::Keyword(intent.to_string())),
    ]);
    let key = state::patcher_state_key_from_parts(None, &props);
    state::reset_patcher_widget_states_for_path(path, key);
    clear_staged_patch_for_path(path);
}

/// The macro view currently open in the patcher for `path`, if any
/// (None = root view). Drives the macro sidebar's selected row.
pub fn active_macro_view_for_path(path: impl AsRef<std::path::Path>) -> Option<String> {
    state::patcher_keys_for_path(path.as_ref())
        .into_iter()
        .find_map(state::active_macro_for_key)
}

/// The `@file` reference of the single selected file-backed tensor node in
/// the patcher for `path`, mirrored by the render pass. Feeds the macro
/// sidebar's asset inspector.
pub fn selected_asset_for_path(path: impl AsRef<std::path::Path>) -> Option<String> {
    state::patcher_keys_for_path(path.as_ref())
        .into_iter()
        .find_map(state::selected_asset_for_key)
}

/// Draw (true, the default) or suppress the breadcrumb and macro back button
/// patchers paint over their canvas. Suppressed, they are not hit-tested
/// either. A host showing the breadcrumb itself (the patch toolbar) turns it
/// off; a patcher's `:breadcrumb-overlay` prop overrides this per widget.
pub fn set_patcher_breadcrumb_overlay(enabled: bool) {
    state::set_breadcrumb_overlay_enabled(enabled);
}

/// The patcher state keys a breadcrumb query targets: those registered for
/// `path`, or the most recently rendered patcher when `path` is None.
fn breadcrumb_target(path: Option<&std::path::Path>) -> Option<(std::path::PathBuf, Vec<u64>)> {
    match path {
        Some(path) => {
            let keys = state::patcher_keys_for_path(path);
            (!keys.is_empty()).then(|| (path.to_path_buf(), keys))
        }
        None => state::last_rendered_patcher()
            .map(|(path, key)| (std::path::PathBuf::from(path), vec![key])),
    }
}

/// The breadcrumb segments (`root`, the file name, then the open macro view
/// if any) of the patcher for `path`, or of the most recently rendered patcher
/// when `path` is None. None when no such patcher has been rendered.
pub fn patcher_breadcrumb_segments(path: Option<&std::path::Path>) -> Option<Vec<String>> {
    let (path, keys) = breadcrumb_target(path)?;
    let active_macro = keys.into_iter().find_map(state::active_macro_for_key);
    Some(state::patcher_breadcrumb_segments(
        &path,
        active_macro.as_deref(),
    ))
}

/// Navigate to the view a breadcrumb segment names (index into
/// `patcher_breadcrumb_segments`): segments 0 and 1 are the root view, so
/// either leaves an open macro the way the canvas back button does. Returns
/// whether the view changed (false for the current, last segment).
pub fn pop_patcher_breadcrumb(path: Option<&std::path::Path>, depth: usize) -> bool {
    let Some((_, keys)) = breadcrumb_target(path) else {
        return false;
    };
    let mut changed = false;
    for key in keys {
        let mut state = state::get_patcher_interaction_state(key);
        // Macro views are one level deep: everything above the open macro
        // (the last segment, index 2) is the root.
        if state.active_macro.is_some() && depth < 2 {
            interaction::navigate_patcher_to_root(key, &mut state);
            changed = true;
        }
    }
    changed
}

/// Navigate the patcher for `path` to a macro view (or the root with None),
/// preserving staged edits — unlike `reload_patcher_macro_view_for_path`,
/// which resets the whole interaction state after a save.
pub fn navigate_patcher_view_for_path(path: impl AsRef<std::path::Path>, macro_name: Option<&str>) {
    for key in state::patcher_keys_for_path(path.as_ref()) {
        let mut state = state::get_patcher_interaction_state(key);
        state.active_macro = macro_name.map(str::to_string);
        state.selected_nodes.clear();
        state.selected_cable = None;
        state.hovered_node = None;
        state.hover_back_button = false;
        state.drag = None;
        state.text_edit = None;
        state::set_patcher_interaction_state(key, state);
    }
}

/// Navigate the patcher for `path` to the view owning `(param <param_name> ...)`
/// (`None` / empty = root, `Some(m)` = macro `m`, preserving staged edits),
/// select the param node, and center the canvas on it on the next render pass.
pub fn focus_param_for_path(
    path: impl AsRef<std::path::Path>,
    param_name: &str,
    macro_name: Option<&str>,
) {
    let target_macro = macro_name
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    for key in state::patcher_keys_for_path(path.as_ref()) {
        let mut state = state::get_patcher_interaction_state(key);
        if state.active_macro != target_macro {
            state.active_macro = target_macro.clone();
        }
        state.selected_cable = None;
        state.hovered_node = None;
        state.hover_back_button = false;
        state.drag = None;
        state.text_edit = None;
        state::set_patcher_interaction_state(key, state);
        state::set_pending_param_focus_for_key(key, Some(param_name.to_string()));
        super::bump_widget_state_revision(key);
    }
}

/// Open a macro view for `path` without a rendered patcher widget, so hosts
/// can test the queries that key off the open view (macro-action buttons, the
/// sidebar's selected row).
#[cfg(any(test, feature = "patcher-test-support"))]
pub fn open_macro_view_for_path_for_test(
    path: impl AsRef<std::path::Path>,
    macro_name: Option<&str>,
) {
    let key = state::patcher_state_key_from_parts(
        None,
        &HashMap::from([(
            "path".to_string(),
            Value::String(path.as_ref().to_string_lossy().into_owned()),
        )]),
    );
    state::register_patcher_path_key(path.as_ref(), key);
    navigate_patcher_view_for_path(path, macro_name);
}

pub fn reload_patcher_macro_view_for_path(
    path: impl AsRef<std::path::Path>,
    macro_name: impl Into<String>,
) {
    let macro_name = macro_name.into();
    for key in state::patcher_keys_for_path(path.as_ref()) {
        state::rebase_patcher_state(key, Some(macro_name.clone()));
    }
}

/// The host saved the patcher's emission over the file the patcher edits:
/// drop the edits that file now contains (and the undo history built on the
/// old source), keeping the open view. Without this the reload replays every
/// node created since the last save on top of the saved copy of it.
pub fn rebase_patcher_state_on_saved_source_for_path(path: impl AsRef<std::path::Path>) {
    // The saved file now holds everything a staged Code → Patch base did.
    clear_staged_patch_for_path(path.as_ref());
    for key in state::patcher_keys_for_path(path.as_ref()) {
        state::rebase_patcher_state(key, state::active_macro_for_key(key));
    }
}

pub fn resolve_agentic_bubble(
    path: impl AsRef<std::path::Path>,
    intent: PatcherIntent,
    bubble_id: &str,
    generation: u64,
    macro_name: &str,
    macro_source: &str,
) -> Result<(), String> {
    let path = path.as_ref();
    let keys = state::patcher_keys_for_path(path);
    if keys.is_empty() {
        return Ok(());
    }
    let has_matching_bubble = keys.iter().any(|key| {
        state::get_patcher_interaction_state(*key)
            .agentic_bubbles
            .get(bubble_id)
            .is_some_and(|bubble| bubble.generation == generation)
    });
    if !has_matching_bubble {
        return Ok(());
    }
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read '{}': {error}", path.display()))?;
    // Ids already present in the source model must not be reused for the
    // created macro-instance node (older generated sources can contain
    // `created-N` bindings).
    let taken_node_ids = parse_source_with_default_library(&source, intent)
        .map(|patch| {
            patch
                .nodes
                .iter()
                .map(|node| node.id.clone())
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let mut wrote = false;
    for key in keys {
        let mut interaction = state::get_patcher_interaction_state(key);
        let Some(bubble) = interaction.agentic_bubbles.get(bubble_id).cloned() else {
            continue;
        };
        if bubble.generation != generation {
            continue;
        }
        let materialized = materialize_agentic_macro_edit(
            &mut interaction,
            bubble.position,
            macro_name,
            macro_source,
            &taken_node_ids,
        );
        if !wrote {
            // §4.5: the agent's code becomes the model and is regenerated
            // canonically; it is only accepted if it projects cleanly.
            let generated =
                generate_source_for_state(&source, intent, &materialized.writeback_state)
                    .map_err(agentic_unprojectable_error)?;
            std::fs::write(path, generated.source)
                .map_err(|error| format!("failed to write '{}': {error}", path.display()))?;
            wrote = true;
        }
        interaction.agentic_morph_nodes.insert(
            materialized.instance_node_id.clone(),
            state::AgenticMorph {
                started_at: Instant::now(),
                from: state::agentic_bubble_pose(bubble_id),
            },
        );
        interaction.agentic_bubbles.remove(bubble_id);
        state::set_patcher_interaction_state(key, interaction);
    }
    Ok(())
}

pub fn resolve_agentic_bubble_macro_edit(
    path: impl AsRef<std::path::Path>,
    intent: PatcherIntent,
    bubble_id: &str,
    generation: u64,
    macro_name: &str,
    macro_source: &str,
) -> Result<(), String> {
    let path = path.as_ref();
    let keys = state::patcher_keys_for_path(path);
    if keys.is_empty() {
        return Ok(());
    }
    let has_matching_bubble = keys.iter().any(|key| {
        state::get_patcher_interaction_state(*key)
            .agentic_bubbles
            .get(bubble_id)
            .is_some_and(|bubble| bubble.generation == generation)
    });
    if !has_matching_bubble {
        return Ok(());
    }
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read '{}': {error}", path.display()))?;
    // §4.5: splice the agent's macro into a candidate source, accept it only
    // if the whole file still projects with zero code islands, and write the
    // canonical regeneration of the resulting model (never the raw splice).
    let candidate = writeback::replace_macro_source(&source, macro_name, macro_source)
        .map_err(|error| format!("{error:?}"))?;
    let candidate_patch = parse_source_with_default_library(&candidate, intent)?;
    if !patch_is_fully_projectable(&candidate_patch) {
        let mut diagnostics = candidate_patch.diagnostics.clone();
        for macro_patch in &candidate_patch.macros {
            diagnostics.extend(macro_patch.patch.diagnostics.iter().cloned());
        }
        return Err(agentic_unprojectable_error(diagnostics.join("; ")));
    }
    // The agent's text only defines the macro body; everything outside it must
    // come from the authored model, not from reparsing the file (spec §4.1b).
    // Regenerating the whole patch off the parse would re-materialize every
    // inline literal in the root scope as a constant node.
    let mut model = match authored_patch_for_path(path, intent) {
        Some(mut base) => {
            match candidate_patch
                .macros
                .iter()
                .find(|macro_patch| macro_patch.name == macro_name)
            {
                Some(edited) => {
                    match base
                        .macros
                        .iter_mut()
                        .find(|macro_patch| macro_patch.name == macro_name)
                    {
                        Some(existing) => *existing = edited.clone(),
                        None => base.macros.push(edited.clone()),
                    }
                    base
                }
                // The splice did not yield the named macro; fall back rather
                // than persist a model missing the thing that was edited.
                None => candidate_patch,
            }
        }
        None => candidate_patch,
    };
    let generated =
        generate::generate_patch_source(&model, intent).map_err(agentic_unprojectable_error)?;
    std::fs::write(path, generated.source)
        .map_err(|error| format!("failed to write '{}': {error}", path.display()))?;
    rematerialize_edited_macro_layout(path, &mut model, macro_name)?;
    for key in keys {
        let mut interaction = state::get_patcher_interaction_state(key);
        let Some(bubble) = interaction.agentic_bubbles.get(bubble_id).cloned() else {
            continue;
        };
        if bubble.generation != generation {
            continue;
        }
        if let AgenticBubbleTarget::EditMacro {
            instance_node_id, ..
        } = bubble.target
        {
            interaction.agentic_morph_nodes.insert(
                instance_node_id,
                state::AgenticMorph {
                    started_at: Instant::now(),
                    from: state::agentic_bubble_pose(bubble_id),
                },
            );
        }
        interaction.agentic_bubbles.remove(bubble_id);
        state::set_patcher_interaction_state(key, interaction);
    }
    Ok(())
}

/// The authored model for `path`, library macros and operator diagnostics
/// resolved — `None` when the item is not patch-authored or predates v3.
fn authored_patch_for_path(path: &std::path::Path, intent: PatcherIntent) -> Option<Patch> {
    sidecar::load_authored_patch(path).map(|patch| resolve_payload_patch(patch, intent))
}

/// A graph-payload model with library macros and operator kinds settled
/// against the default library (payloads store neither; spec §4.1b).
fn resolve_payload_patch(mut patch: Patch, intent: PatcherIntent) -> Patch {
    if let Some(root) = crate::defmacro_library::default_library_root() {
        let (_, library) = cached_defmacro_library(&root);
        lisp::resolve_library_macros(&mut patch, &library, intent);
    }
    lisp::resolve_node_operators(&mut patch);
    patch
}

/// Persist layout for a model whose macro scope was just rewritten. Every
/// scope but the edited one keeps its saved layout; the edited macro gets
/// fresh placement because its node set changed wholesale.
fn rematerialize_edited_macro_layout(
    path: &std::path::Path,
    patch: &mut Patch,
    macro_name: &str,
) -> Result<(), String> {
    let excluded = std::iter::once(macro_name.to_string()).collect();
    sidecar::apply_or_materialize_excluding_macro_scopes(path, patch, &excluded)
}

pub fn resolve_agentic_bubble_answer(
    path: impl AsRef<std::path::Path>,
    bubble_id: &str,
    generation: u64,
    answer: impl Into<String>,
) {
    let answer = answer.into();
    for key in state::patcher_keys_for_path(path.as_ref()) {
        let mut interaction = state::get_patcher_interaction_state(key);
        if let Some(bubble) = interaction.agentic_bubbles.get_mut(bubble_id)
            && bubble.generation == generation
        {
            bubble.state = state::AgenticBubbleState::Answer {
                text: answer.clone(),
                answered_at: Instant::now(),
            };
        }
        state::set_patcher_interaction_state(key, interaction);
    }
}

/// Apply an agent connection plan to the patcher for `path`
/// (docs/patcher-agentic-connect-spec.md §7-§9).
///
/// Unlike the create and edit bubbles this writes no source: every op is an
/// edit the canvas already makes, and the whole plan lands in a single
/// interaction-state write so one Cmd+Z undoes the wiring.
pub fn resolve_agentic_bubble_connections(
    path: impl AsRef<std::path::Path>,
    intent: PatcherIntent,
    bubble_id: &str,
    generation: u64,
    ops: &[PatcherConnectOp],
) -> Result<PatcherConnectReport, String> {
    let path = path.as_ref();
    let keys = state::patcher_keys_for_path(path);
    if keys.is_empty() {
        return Ok(PatcherConnectReport::default());
    }
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read '{}': {error}", path.display()))?;
    let root_patch = parse_source_with_default_library(&source, intent)?;
    let mut report = None;
    let mut refusal = None;
    for key in keys {
        let mut interaction = state::get_patcher_interaction_state(key);
        let Some(bubble) = interaction.agentic_bubbles.get(bubble_id).cloned() else {
            continue;
        };
        if bubble.generation != generation
            || !matches!(bubble.target, AgenticBubbleTarget::ConnectNode { .. })
        {
            continue;
        }
        let view_key = active_patcher_view_key(&interaction);
        if view_key != bubble.view_key {
            // Node ids are only unique per scope, so a plan composed against
            // another view would wire the wrong nodes. Leave the bubble in
            // place for Cmd+R once the canvas is back where it was.
            refusal = Some(
                "the patcher moved to a different view — press Cmd+R to retry from the view the \
                 node lives in"
                    .to_string(),
            );
            continue;
        }
        let patch = active_patcher_patch(&root_patch, &interaction);
        let patch = patch_with_interaction_state(patch, &interaction, &view_key);
        let applied = connect::apply_connect_plan(&mut interaction, &patch, &view_key, ops);
        if applied.applied.is_empty() && !applied.skipped.is_empty() {
            // Nothing survived validation: leave the bubble alone so the
            // existing Cmd+R retry works against the reported reasons.
            refusal = Some(applied.skipped.join("; "));
            continue;
        }
        // An empty plan is the agent saying "nothing to wire": close the
        // bubble as a success rather than reporting a reasonless failure.
        interaction.agentic_bubbles.remove(bubble_id);
        state::set_patcher_interaction_state(key, interaction);
        report.get_or_insert(applied);
    }
    // A matched bubble always leaves either a report or a refusal behind, so
    // the empty-empty case is only "no bubble here", which is not an error.
    match (report, refusal) {
        (Some(report), _) => Ok(report),
        (None, Some(refusal)) => Err(refusal),
        (None, None) => Ok(PatcherConnectReport::default()),
    }
}

struct MaterializedAgenticMacro {
    instance_node_id: String,
    writeback_state: state::PatcherInteractionState,
}

fn materialize_agentic_macro_edit(
    interaction: &mut state::PatcherInteractionState,
    position: (f32, f32),
    macro_name: &str,
    macro_source: &str,
    taken_node_ids: &HashSet<String>,
) -> MaterializedAgenticMacro {
    let node_id =
        state::allocate_created_node_avoiding(interaction, "root", position, taken_node_ids);
    let node_key = state::node_edit_key("root", &node_id);
    if let Some(edit) = interaction.edit_state.nodes.get_mut(&node_key) {
        edit.text = macro_name.to_string();
    }
    let macro_edit = state::PatcherMacroEdit {
        name: macro_name.to_string(),
        instance_node_id: node_id.clone(),
        source: Some(macro_source.to_string()),
    };
    interaction
        .edit_state
        .created_macros
        .insert(macro_name.to_string(), macro_edit.clone());

    let mut writeback_state = state::PatcherInteractionState::default();
    writeback_state.edit_state.next_created_node = interaction.edit_state.next_created_node;
    if let Some(edit) = interaction.edit_state.nodes.get(&node_key).cloned() {
        writeback_state.edit_state.nodes.insert(node_key, edit);
    }
    writeback_state
        .edit_state
        .created_macros
        .insert(macro_name.to_string(), macro_edit);

    MaterializedAgenticMacro {
        instance_node_id: node_id,
        writeback_state,
    }
}

pub fn fail_agentic_bubble(
    path: impl AsRef<std::path::Path>,
    bubble_id: &str,
    generation: u64,
    summary: impl Into<String>,
    raw_output: impl Into<String>,
) {
    let summary = summary.into();
    let raw_output = raw_output.into();
    for key in state::patcher_keys_for_path(path.as_ref()) {
        let mut interaction = state::get_patcher_interaction_state(key);
        if let Some(bubble) = interaction.agentic_bubbles.get_mut(bubble_id)
            && bubble.generation == generation
        {
            bubble.state = state::AgenticBubbleState::Error {
                summary: summary.clone(),
                raw_output: raw_output.clone(),
                failed_at: Instant::now(),
            };
        }
        state::set_patcher_interaction_state(key, interaction);
    }
}

pub fn patcher_has_text_edit(node: &crate::layout::LayoutNode) -> bool {
    if node.widget_type != "patcher" {
        return false;
    }
    let state = state::get_patcher_interaction_state(state::patcher_state_key(node));
    // An answer bubble's follow-up composer takes typing too, so it has to count
    // as text entry or the editor swallows the space bar as a transport key.
    state.text_edit.is_some()
        || state::editing_agentic_bubble_id(&state).is_some()
        || state::answering_agentic_bubble_id(&state).is_some()
}

/// Drag types accepted from the patcher sidebar. Macro drops create a call;
/// asset drops create a file-backed tensor with shape read from the asset.
pub const PATCHER_MACRO_DRAG_TYPE: &str = "dgen-macro";
pub const PATCHER_ASSET_DRAG_TYPE: &str = "dgen-asset";

pub fn patcher_accepts_drop(node: &LayoutNode, drag_type: &str) -> bool {
    node.widget_type == "patcher"
        && matches!(
            drag_type,
            PATCHER_MACRO_DRAG_TYPE | PATCHER_ASSET_DRAG_TYPE
        )
}

fn drop_payload_string(payload: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = payload else {
        return None;
    };
    let value = map.get(key)?;
    match &*value.borrow() {
        Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    }
}

fn macro_drop_payload_name(payload: &Value) -> Option<String> {
    drop_payload_string(payload, "name").or_else(|| drop_payload_string(payload, "label"))
}

fn asset_drop_node_text(payload: &Value) -> Option<String> {
    let reference = drop_payload_string(payload, "file")?;
    let reference_path = Path::new(&reference);
    if reference_path.is_absolute()
        || !reference_path
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
        || reference
            .chars()
            .any(|character| character == '"' || character.is_control())
    {
        return None;
    }
    let source_path = PathBuf::from(drop_payload_string(payload, "source-path")?);
    let shape = assets::read_tensor_asset_shape(&source_path)?;
    let shape = shape
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    let quoted_reference = serde_json::to_string(&reference).ok()?;
    Some(lisp::normalize_editor_node_text(&format!(
        "tensor @shape [{shape}] @file {quoted_reference}"
    )))
}

pub(crate) struct ImportedPatcherAsset {
    pub(crate) output: super::EventOutput,
    pub(crate) destination: PathBuf,
}

fn files_equal(left: &Path, right: &Path) -> std::io::Result<bool> {
    if std::fs::metadata(left)?.len() != std::fs::metadata(right)?.len() {
        return Ok(false);
    }
    let mut left = std::io::BufReader::new(std::fs::File::open(left)?);
    let mut right = std::io::BufReader::new(std::fs::File::open(right)?);
    let mut left_buffer = [0_u8; 64 * 1024];
    let mut right_buffer = [0_u8; 64 * 1024];
    loop {
        let left_len = left.read(&mut left_buffer)?;
        let right_len = right.read(&mut right_buffer)?;
        if left_len != right_len || left_buffer[..left_len] != right_buffer[..right_len] {
            return Ok(false);
        }
        if left_len == 0 {
            return Ok(true);
        }
    }
}

fn copy_asset_without_overwriting(
    source: &Path,
    waves_dir: &Path,
) -> Result<(PathBuf, bool), String> {
    let filename = source
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("Dropped asset has no file name: {}", source.display()))?;
    let filename_path = Path::new(filename);
    let stem = filename_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| {
            format!(
                "Dropped asset file name is not valid UTF-8: {}",
                source.display()
            )
        })?;
    let extension = filename_path.extension().and_then(|extension| extension.to_str());

    std::fs::create_dir_all(waves_dir)
        .map_err(|error| format!("Could not create {}: {error}", waves_dir.display()))?;
    for suffix in 0_u64.. {
        let candidate_name = if suffix == 0 {
            filename.to_owned()
        } else if let Some(extension) = extension {
            format!("{stem}-{suffix}.{extension}").into()
        } else {
            format!("{stem}-{suffix}").into()
        };
        let destination = waves_dir.join(candidate_name);
        if destination.exists() {
            if files_equal(source, &destination).unwrap_or(false) {
                return Ok((destination, false));
            }
            continue;
        }

        let mut input = std::fs::File::open(source).map_err(|error| {
            format!(
                "Could not open dropped asset {}: {error}",
                source.display()
            )
        })?;
        let mut output = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Could not create imported asset {}: {error}",
                    destination.display()
                ));
            }
        };
        if let Err(error) = std::io::copy(&mut input, &mut output).and_then(|_| output.flush()) {
            drop(output);
            let _ = std::fs::remove_file(&destination);
            return Err(format!(
                "Could not copy dropped asset to {}: {error}",
                destination.display()
            ));
        }
        return Ok((destination, true));
    }
    unreachable!("u64 asset-name suffix space exhausted")
}

/// Copies an OS-dropped tensor asset under the patch's `waves/` directory and
/// stages the same normalized tensor-node writeback used by sidebar drops.
pub(crate) fn import_patcher_asset_file(
    node: &LayoutNode,
    source: &Path,
    local_col: f32,
    local_row: f32,
) -> Result<ImportedPatcherAsset, String> {
    if !source
        .metadata()
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
    {
        return Err(format!("Dropped asset is not a regular file: {}", source.display()));
    }
    assets::read_tensor_asset_shape(source).ok_or_else(|| {
        format!(
            "Dropped file is not a tensor JSON asset with a non-empty positive shape: {}",
            source.display()
        )
    })?;
    let patch_path = prop_str(&node.props, "path")
        .or_else(|| prop_str(&node.props, "file"))
        .map(PathBuf::from)
        .ok_or_else(|| "Patcher has no source path for asset import".to_string())?;
    let draft_dir = patch_path.parent().ok_or_else(|| {
        format!(
            "Patcher source has no parent directory: {}",
            patch_path.display()
        )
    })?;
    let (destination, created_file) =
        copy_asset_without_overwriting(source, &draft_dir.join("waves"))?;
    let filename = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "Imported asset name is not valid UTF-8: {}",
                destination.display()
            )
        })?;
    let reference = format!("waves/{filename}");
    let payload = Value::Map(HashMap::from([
        (
            "file".to_string(),
            Rc::new(RefCell::new(Value::String(reference))),
        ),
        (
            "source-path".to_string(),
            Rc::new(RefCell::new(Value::String(
                destination.to_string_lossy().into_owned(),
            ))),
        ),
    ]));
    let Some(output) = handle_patcher_drop(
        node,
        PATCHER_ASSET_DRAG_TYPE,
        &payload,
        local_col,
        local_row,
    ) else {
        if created_file {
            let _ = std::fs::remove_file(&destination);
        }
        return Err("Could not insert a tensor node for the imported asset".to_string());
    };
    Ok(ImportedPatcherAsset {
        output,
        destination,
    })
}

/// Drop a sidebar item onto the patcher canvas, then emit the standard
/// writeback payload so the host persists and recompiles exactly as for a
/// typed node.
pub fn handle_patcher_drop(
    node: &LayoutNode,
    drag_type: &str,
    payload: &Value,
    local_col: f32,
    local_row: f32,
) -> Option<super::EventOutput> {
    if !patcher_accepts_drop(node, drag_type) {
        return None;
    }
    let node_text = match drag_type {
        PATCHER_MACRO_DRAG_TYPE => macro_drop_payload_name(payload)?,
        PATCHER_ASSET_DRAG_TYPE => asset_drop_node_text(payload)?,
        _ => return None,
    };
    let key = state::patcher_state_key(node);
    let (_, root_patch) = load_patch_from_props(&node.props).ok()?;
    let mut state = state::get_patcher_interaction_state(key);
    // A macro view must not gain a node calling the macro it defines.
    if drag_type == PATCHER_MACRO_DRAG_TYPE
        && state.active_macro.as_deref() == Some(node_text.as_str())
    {
        return None;
    }
    let view_key = state::active_patcher_view_key(&state);
    let patch = state::active_patcher_patch(&root_patch, &state);
    let patch = state::patch_with_interaction_state(patch, &state, &view_key);
    let mut pan_state = state::get_patcher_pan_state(key);
    interaction::sync_patcher_pan_bounds_from_patch(node, &mut pan_state, &patch);
    let position = geometry::screen_to_model(node.rect, &pan_state, (local_col, local_row));
    let taken_node_ids = patch
        .nodes
        .iter()
        .map(|patch_node| patch_node.id.clone())
        .collect::<HashSet<_>>();
    let created_id =
        state::allocate_created_node_avoiding(&mut state, &view_key, position, &taken_node_ids);
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key(&view_key, &created_id))?
        .text = lisp::normalize_editor_node_text(&node_text);
    state::set_patcher_interaction_state(key, state);
    patcher_change_output(node, patcher_preview_payload(node))
}

#[cfg(any(test, feature = "patcher-test-support"))]
pub fn emit_patch_writeback_with_inserted_node_before_first_output(
    source: &str,
    intent: PatcherIntent,
    node_text: &str,
) -> Result<String, String> {
    let patch = parse_patch_source(source, intent)?;
    let output_node = patch
        .nodes
        .iter()
        .find(|node| node.kind == NodeKind::Out)
        .ok_or_else(|| "patch has no output node".to_string())?;
    let incoming = patch
        .connections
        .iter()
        .find(|connection| connection.to_node == output_node.id && connection.to_input == 0)
        .ok_or_else(|| "output node has no incoming signal connection".to_string())?;
    let mut state = state::PatcherInteractionState::default();
    let view_key = "root";
    let inserted = state::allocate_created_node(&mut state, view_key, (1.0, 1.0));
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key(view_key, &inserted))
        .expect("created node edit should be present")
        .text = node_text.to_string();
    state
        .edit_state
        .deleted_connections
        .insert(state::connection_edit_key(
            view_key,
            &state::source_connection_id(incoming),
        ));
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: incoming.from_node.clone(),
            output_index: incoming.from_output,
        },
        model::InputPortRef {
            node_id: inserted.clone(),
            input_index: 0,
        },
    );
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: inserted,
            output_index: 0,
        },
        model::InputPortRef {
            node_id: output_node.id.clone(),
            input_index: 0,
        },
    );

    generate_source_for_state(source, intent, &state).map(|generated| generated.source)
}

#[cfg(any(test, feature = "patcher-test-support"))]
pub fn emit_patch_writeback_with_first_node_text_edit(
    source: &str,
    intent: PatcherIntent,
    op: &str,
    edited_text: &str,
) -> Result<String, String> {
    let patch = parse_patch_source(source, intent)?;
    let node = patch
        .nodes
        .iter()
        .find(|node| node.op == op)
        .ok_or_else(|| format!("patch has no `{op}` node"))?;
    let mut state = state::PatcherInteractionState::default();
    state::set_node_edit_position(
        &mut state,
        "root",
        node,
        node.position,
        display::node_display_label(node),
    );
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key("root", &node.id))
        .expect("source node edit should be present")
        .text = edited_text.to_string();

    generate_source_for_state(source, intent, &state).map(|generated| generated.source)
}

#[cfg(any(test, feature = "patcher-test-support"))]
pub fn emit_patch_writeback_with_created_phasor_multiply_before_first_output(
    source: &str,
    intent: PatcherIntent,
    phasor_frequency_text: &str,
) -> Result<String, String> {
    let patch = parse_patch_source(source, intent)?;
    let output_node = patch
        .nodes
        .iter()
        .find(|node| node.kind == NodeKind::Out)
        .ok_or_else(|| "patch has no output node".to_string())?;
    let incoming = patch
        .connections
        .iter()
        .find(|connection| connection.to_node == output_node.id && connection.to_input == 0)
        .ok_or_else(|| "output node has no incoming signal connection".to_string())?;
    let mut state = state::PatcherInteractionState::default();
    let view_key = "root";
    let multiply = state::allocate_created_node(&mut state, view_key, (1.0, 1.0));
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key(view_key, &multiply))
        .expect("created multiply edit should be present")
        .text = "*".to_string();
    let phasor = state::allocate_created_node(&mut state, view_key, (2.0, 1.0));
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key(view_key, &phasor))
        .expect("created phasor edit should be present")
        .text = "phasor".to_string();
    let frequency = state::allocate_created_node(&mut state, view_key, (2.0, 0.0));
    state
        .edit_state
        .nodes
        .get_mut(&state::node_edit_key(view_key, &frequency))
        .expect("created frequency edit should be present")
        .text = phasor_frequency_text.to_string();
    state
        .edit_state
        .deleted_connections
        .insert(state::connection_edit_key(
            view_key,
            &state::source_connection_id(incoming),
        ));
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: incoming.from_node.clone(),
            output_index: incoming.from_output,
        },
        model::InputPortRef {
            node_id: multiply.clone(),
            input_index: 0,
        },
    );
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: frequency,
            output_index: 0,
        },
        model::InputPortRef {
            node_id: phasor.clone(),
            input_index: 0,
        },
    );
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: phasor,
            output_index: 0,
        },
        model::InputPortRef {
            node_id: multiply.clone(),
            input_index: 1,
        },
    );
    state::allocate_created_connection(
        &mut state,
        view_key,
        model::OutputPortRef {
            node_id: multiply,
            output_index: 0,
        },
        model::InputPortRef {
            node_id: output_node.id.clone(),
            input_index: 0,
        },
    );

    generate_source_for_state(source, intent, &state).map(|generated| generated.source)
}

use display::{node_display_label, preview};
use emit::debug_log_patch_lisp;
use interaction::{
    PatcherChangeKind, connect_last_touched_nodes, copy_selected_patcher_nodes,
    NodeTextCaret, begin_patcher_node_text_edit, create_patcher_comment_at_pointer,
    create_patcher_node_below_anchor,
    handle_patcher_double_click, handle_patcher_pointer_down,
    handle_patcher_pointer_drag, handle_patcher_pointer_moved, handle_patcher_pointer_up,
    open_selected_macro_node, pan_patcher_by_delta, pan_patcher_by_wheel, paste_patcher_clipboard,
    promote_created_macro_definition, zoom_patcher_by_magnify,
};
use metrics::{DEFAULT_HEIGHT, DEFAULT_WIDTH, TOUCHPAD_PAN_SPEED_CELLS_PER_PIXEL};
use state::{
    AgenticBubbleState, AgenticBubbleTarget, ConnectSubject, active_patcher_patch,
    active_patcher_view_key, allocate_agentic_bubble, allocate_agentic_bubble_with_target,
    apply_patcher_history_step, debug_log_edit_event, debug_log_writeback_event,
    delete_connection_edit_or_mark_deleted, delete_selected_nodes, editing_agentic_bubble_id,
    get_patcher_interaction_state, patch_with_interaction_state,
    patcher_state_key_from_parts, prune_unreferenced_created_macros, set_connection_segment_edit,
    set_patcher_interaction_state, set_patcher_interaction_state_without_history,
};
use text::{
    apply_patcher_autocomplete, cancel_patcher_text_edit,
    clamp_patcher_autocomplete_selection_with_macros,
    move_patcher_autocomplete_selection, patcher_autocomplete_is_open,
};

use super::text_input::{TextEditOutcome, apply_text_entry_key};
use super::{CellBuffer, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent};
use super::{GpuPrimitive, WidgetViewport};
use crate::layout::{
    Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num, get_stable_widget_id,
};
use crate::parser::{ASTParser, Expression, Parser, format_expression};
use crate::live_audio::ProbeView;
use crate::vm::Value;
use std::time::Instant;
use text_metrics::cache_text_widths;

pub struct PatcherWidget;

pub static PATCHER_WIDGET: PatcherWidget = PatcherWidget;

impl WidgetDefinition for PatcherWidget {
    fn names(&self) -> &'static [&'static str] {
        &["patcher"]
    }

    fn doc(&self) -> &'static str {
        "The visual patch editor (Max-style boxes and cables) for a DGenLisp dsp.lisp \
instrument or effect. :path (alias :file) names the dsp.lisp source the canvas \
loads and edits, and :intent is :instrument (default) or :effect. The widget \
owns all editing gestures itself (place, connect, move, inline text, undo, \
keyboard commands) and keeps its state per :path; the host reacts through :on-change. \
:on-change receives one map whose :status says what happened: :valid (:path \
:source :compile-source :layout, the regenerated Lisp to write back and \
compile), :invalid (:path :diagnostic), :layout (:path :layout, a \
layout-only move), :changed (:path, with :deferred-preview true, where the \
host regenerates later) or :agentic-submit (:path :intent :bubble-id \
:generation :prompt :macro-name :x :y, an in-canvas agent prompt). \
:on-right-click receives the usual pointer event map. :fit true zooms to fit \
the patch, :initial-zoom sets a starting zoom, :breadcrumb-overlay shows or \
hides the subpatch breadcrumb, :defmacro-library-root points at the macro \
library, :agent-model labels the agent model. Default size 96 x 38 cells; \
:width/:height accept :fill. Example: (patcher :intent :effect :width :fill \
:height :fill :path \"effects/lexilush/dsp.lisp\" :on-change on-patch-change)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "path", "file", "intent", "on-change", "on-right-click", "fit", "initial-zoom",
            "deferred-preview", "breadcrumb-overlay", "defmacro-library-root", "agent-model",
            "width", "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = if matches!(prop_keyword(node, "width").as_deref(), Some("fill")) {
            constraints.max_width
        } else {
            get_prop_num(node, "width")
                .map(f64_to_f32)
                .unwrap_or(DEFAULT_WIDTH)
                .min(constraints.max_width.max(1.0))
        };
        let height = if matches!(prop_keyword(node, "height").as_deref(), Some("fill")) {
            constraints.max_height
        } else {
            get_prop_num(node, "height")
                .map(f64_to_f32)
                .unwrap_or(DEFAULT_HEIGHT)
        };
        cache_patcher_text_widths(node, ctx);
        Some(Size {
            width: width.max(1.0),
            height: height.max(1.0),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        render::render_tui(props, rect, buf);
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        modifiers: KeyModifiers,
        cell_w: f32,
        cell_h: f32,
    ) -> MouseEventOutcome {
        match mouse_kind {
            // Plain right-click never reaches here: `map_mouse_event` claims
            // it for every widget and builds this widget's payload with
            // `patcher_context_menu_info`. macOS convention: ctrl+click is a right-click synonym, only when
            // the widget opts in via :on-right-click (as box/tree do).
            MouseEventKind::Down(MouseButton::Left)
                if modifiers.contains(KeyModifiers::CONTROL)
                    && node.props.contains_key("on-right-click") =>
            {
                MouseEventOutcome::Dispatch(WidgetEvent::Custom(patcher_context_menu_info(
                    node, modifiers, local_col, local_row,
                )))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // The chevron is drawn over a bubble, which is drawn over the
                // canvas, so it has to claim the click before the patcher's own
                // hit testing turns it into a selection or a marquee.
                if let Some(event) = handle_agentic_send_click(node, local_col, local_row) {
                    return MouseEventOutcome::Dispatch(event);
                }
                // Ghost cables and their Connect / × chips sit over the canvas
                // the same way, so they claim the click ahead of selection.
                if let Some(event) = jev::handle_jev_click(node, local_col, local_row) {
                    return MouseEventOutcome::Dispatch(event);
                }
                handle_patcher_pointer_down(node, local_col, local_row, modifiers, cell_w, cell_h);
                MouseEventOutcome::Consume
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                handle_patcher_pointer_drag(node, local_col, local_row, modifiers, cell_w, cell_h);
                MouseEventOutcome::Consume
            }
            MouseEventKind::Up(MouseButton::Left) => MouseEventOutcome::Dispatch(
                patcher_widget_event(handle_patcher_pointer_up(node, local_col, local_row)),
            ),
            MouseEventKind::Moved => {
                handle_patcher_pointer_moved(node, local_col, local_row, cell_w, cell_h);
                MouseEventOutcome::Consume
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {
                pan_patcher_by_wheel(node, mouse_kind);
                MouseEventOutcome::Consume
            }
            _ => MouseEventOutcome::Consume,
        }
    }

    fn scroll_gesture_event(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Option<WidgetEvent> {
        pan_patcher_by_delta(
            node,
            -delta_x * TOUCHPAD_PAN_SPEED_CELLS_PER_PIXEL,
            -delta_y * TOUCHPAD_PAN_SPEED_CELLS_PER_PIXEL,
        );
        Some(WidgetEvent::Custom(Value::Nil))
    }

    fn magnify_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        delta: f64,
    ) -> Option<WidgetEvent> {
        if zoom_patcher_by_magnify(node, local_col, local_row, delta) {
            Some(WidgetEvent::Custom(Value::Nil))
        } else {
            None
        }
    }

    fn captures_scroll_gesture(&self, _node: &LayoutNode) -> bool {
        true
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn unclamped_drag(&self) -> bool {
        true
    }

    fn double_click_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        if handle_patcher_double_click(node, local_col, local_row) {
            Some(WidgetEvent::Custom(Value::Nil))
        } else {
            None
        }
    }

    fn key_event(&self, node: &LayoutNode, key_event: WidgetKeyEvent) -> Option<WidgetEvent> {
        let key = patcher_state_key(node);
        let mut state = get_patcher_interaction_state(key);
        let view_key = active_patcher_view_key(&state);
        let (autocomplete_macros, autocomplete_symbols) = if state.text_edit.is_some()
            && !matches!(key_event.code, KeyCode::Enter | KeyCode::Esc)
        {
            autocomplete_scope_for_state(node, &state, &view_key)
        } else {
            (Vec::new(), Vec::new())
        };
        let autocomplete_asset_paths = state.autocomplete_asset_paths.clone();
        if let Ok((path, _)) = load_patch_from_props(&node.props) {
            state::register_patcher_path_key(path, key);
        }
        if let Some(bubble_id) = editing_agentic_bubble_id(&state) {
            return handle_agentic_bubble_edit_key(node, key, state, bubble_id, key_event);
        }
        // A settled answer keeps a follow-up box open, so typing continues the
        // conversation. Command-chords are left alone so Cmd+K, Cmd+Z and the
        // rest still reach the patcher with an answer on screen.
        if !key_event
            .modifiers
            .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL)
            && let Some(bubble_id) = state::answering_agentic_bubble_id(&state)
        {
            return handle_agentic_bubble_follow_up_key(node, key, state, bubble_id, key_event);
        }
        // Outside text entry every patcher key is a named command bound from
        // Lisp (content/ui/patcher.lisp): the widget refuses the key, the
        // editor hands it to the widget's :on-focus-key, and the binding
        // there runs `patcher-command` against this node. The two chords
        // that commit an open edit before acting (create-below, connect-
        // last-two) are refused the same way; the command does the commit.
        if state.text_edit.is_none()
            || (has_primary_shortcut_modifier(key_event.modifiers)
                && matches!(key_event.code, KeyCode::Enter | KeyCode::Up))
        {
            record_focus_key_target(node);
            return None;
        }
        // A comment takes hard line breaks (Shift+Return) and keeps them in
        // pasted text; every other box is one line.
        let editing_comment = state.text_edit.as_ref().is_some_and(|edit| edit.comment);
        match key_event.code {
            KeyCode::Enter
                if state.text_edit.is_some()
                    && !(editing_comment && key_event.modifiers.contains(KeyModifiers::SHIFT)) =>
            {
                let changed = commit_active_patcher_text_edit(node, &mut state, &view_key);
                if changed && emit::debug_lisp_logging_enabled()
                    && let Some(patch) = debug_patch_for_state(node, &state, &view_key)
                {
                    debug_log_patch_lisp(&view_key, &patch);
                }
                set_patcher_interaction_state(key, state);
                Some(patcher_semantic_event(changed))
            }
            KeyCode::Esc if state.text_edit.is_some() => {
                cancel_patcher_text_edit(&mut state, &view_key);
                set_patcher_interaction_state(key, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Tab if state.text_edit.is_some() => {
                if let Some(edit) = state.text_edit.as_mut() {
                    apply_patcher_autocomplete(
                        edit,
                        &autocomplete_macros,
                        &autocomplete_asset_paths,
                        &autocomplete_symbols,
                    );
                }
                set_patcher_interaction_state(key, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Down
                if state.text_edit.as_ref().is_some_and(|edit| {
                    patcher_autocomplete_is_open(
                        edit,
                        &autocomplete_macros,
                        &autocomplete_asset_paths,
                        &autocomplete_symbols,
                    )
                }) =>
            {
                if let Some(edit) = state.text_edit.as_mut() {
                    move_patcher_autocomplete_selection(
                        edit,
                        &autocomplete_macros,
                        &autocomplete_asset_paths,
                        &autocomplete_symbols,
                        1,
                    );
                }
                set_patcher_interaction_state(key, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Up
                if state.text_edit.as_ref().is_some_and(|edit| {
                    patcher_autocomplete_is_open(
                        edit,
                        &autocomplete_macros,
                        &autocomplete_asset_paths,
                        &autocomplete_symbols,
                    )
                }) =>
            {
                if let Some(edit) = state.text_edit.as_mut() {
                    move_patcher_autocomplete_selection(
                        edit,
                        &autocomplete_macros,
                        &autocomplete_asset_paths,
                        &autocomplete_symbols,
                        -1,
                    );
                }
                set_patcher_interaction_state(key, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            _ => {
                let edit = state.text_edit.as_mut()?;
                match apply_text_entry_key(
                    &edit.text,
                    &mut edit.state,
                    key_event,
                    editing_comment,
                    None,
                )? {
                    TextEditOutcome::Changed(new_text) => {
                        // `;` opening an empty box turns it into a comment;
                        // the marker is consumed, not shown.
                        if !edit.comment
                            && edit.text.is_empty()
                            && comment::is_comment_text(&new_text)
                        {
                            let prose = comment::comment_body(&new_text).to_string();
                            edit.comment = true;
                            edit.state.cursor_pos = prose.chars().count();
                            edit.state.selection_anchor = None;
                            edit.text = prose;
                        } else {
                            edit.text = new_text;
                        }
                        clamp_patcher_autocomplete_selection_with_macros(
                            edit,
                            &autocomplete_macros,
                            &autocomplete_asset_paths,
                            &autocomplete_symbols,
                        );
                        set_patcher_interaction_state(key, state);
                        Some(WidgetEvent::Custom(Value::Nil))
                    }
                    TextEditOutcome::StateOnly => {
                        set_patcher_interaction_state(key, state);
                        Some(WidgetEvent::Custom(Value::Nil))
                    }
                }
            }
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<super::EventOutput> {
        match event {
            WidgetEvent::Custom(Value::Keyword(kind)) if kind == "semantic-change" => {
                patcher_change_output(node, patcher_preview_payload(node))
            }
            WidgetEvent::Custom(Value::Map(map))
                if map.get("status").is_some_and(|value| {
                    matches!(&*value.borrow(), Value::Keyword(kind) if kind.starts_with("agentic-"))
                }) =>
            {
                patcher_change_output(node, Value::Map(map))
            }
            WidgetEvent::Custom(Value::Keyword(kind)) if kind == "layout-change" => {
                patcher_change_output(node, patcher_layout_payload(node))
            }
            WidgetEvent::Custom(Value::Map(map))
                if map.get("phase").is_some_and(|value| {
                    matches!(&*value.borrow(), Value::String(phase) if phase == "right-click")
                }) =>
            {
                let callback = node.props.get("on-right-click")?.clone();
                Some(super::EventOutput {
                    callback,
                    args: vec![Value::Map(map)],
                })
            }
            WidgetEvent::Custom(Value::Bool(true)) => {
                patcher_change_output(node, patcher_preview_payload(node))
            }
            WidgetEvent::Custom(Value::Nil) | WidgetEvent::Custom(Value::Bool(false)) => None,
            _ => None,
        }
    }

    fn wants_animation_frames(&self, node: &LayoutNode) -> bool {
        let state = get_patcher_interaction_state(patcher_state_key(node));
        state.agentic_bubbles.values().any(|bubble| {
            // Shrinking out wins: a dismissed bubble animates regardless of the
            // state it was dismissed from. It keeps asking for frames past the
            // end of its own animation so the frame that draws it *gone* gets
            // rendered — see `AGENTIC_ANIMATION_SETTLE_SECS`.
            if bubble.is_dismissed() {
                return !bubble.close_settled();
            }
            let state_animating = match bubble.state {
                AgenticBubbleState::Pending { .. } => true,
                AgenticBubbleState::Answer { answered_at, .. } => {
                    answered_at.elapsed().as_secs_f32() < metrics::AGENTIC_ANSWER_RESIZE_SECS
                }
                _ => false,
            };
            state_animating
                || bubble.created_at.elapsed().as_secs_f32() < metrics::AGENTIC_APPEAR_SECS
        }) || state.agentic_morph_nodes.values().any(|morph| {
            // Same settle window: the node's chrome only reaches its resting
            // look on the frame after the morph stops returning one.
            morph.started_at.elapsed().as_secs_f32()
                < metrics::AGENTIC_MORPH_COLOR_SECS + metrics::AGENTIC_ANIMATION_SETTLE_SECS
        })
    }

    fn animation_frame_policy(&self) -> super::AnimationFramePolicy {
        super::AnimationFramePolicy::RuntimeState
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        render::build_primitives_for_patcher(node, viewport)
    }
}

/// Commit the active node text edit (if any) including created-macro
/// promotion; returns whether the patch semantically changed.
fn commit_active_patcher_text_edit(
    node: &LayoutNode,
    state: &mut state::PatcherInteractionState,
    view_key: &str,
) -> bool {
    let Some((committed_node_id, previous_text)) = state
        .text_edit
        .as_ref()
        .map(|edit| (edit.node_id.clone(), edit.original_text.clone()))
    else {
        return false;
    };
    let root_patch = load_patch_from_props(&node.props).ok().map(|(_, patch)| patch);
    let changed = text::commit_patcher_text_edit(state, view_key, |state, edit_key| {
        probe::taken_probe_ids_in(root_patch.as_ref(), state, Some(edit_key))
    });
    let promoted_macro = root_patch.as_ref().is_some_and(|root_patch| {
        promote_created_macro_definition(root_patch, state, view_key, &committed_node_id)
    });
    // Retyping a local macro instance's name renames the macro and every
    // call to it (that is how an encapsulated `sub1` gets a real name)
    // rather than leaving a call to an operator that does not exist.
    let renamed_macro = encapsulate::rename_macro_from_instance_text(
        node,
        state,
        view_key,
        &committed_node_id,
        &previous_text,
    );
    changed || promoted_macro || renamed_macro
}

fn handle_agentic_bubble_edit_key(
    node: &LayoutNode,
    key: u64,
    mut state: state::PatcherInteractionState,
    bubble_id: String,
    key_event: WidgetKeyEvent,
) -> Option<WidgetEvent> {
    match key_event.code {
        KeyCode::Enter => submit_agentic_bubble_prompt(node, key, state, &bubble_id),
        KeyCode::Esc => {
            // Kept in the map so it can shrink out; `is_dismissed` makes it
            // invisible to everything else from here.
            if let Some(bubble) = state.agentic_bubbles.get_mut(&bubble_id) {
                bubble.closing_at = Some(Instant::now());
            }
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        _ => {
            let bubble = state.agentic_bubbles.get_mut(&bubble_id)?;
            match apply_text_entry_key(
                &bubble.prompt,
                &mut bubble.text_state,
                key_event,
                false,
                None,
            )? {
                TextEditOutcome::Changed(new_text) => {
                    bubble.prompt = new_text;
                    set_patcher_interaction_state(key, state);
                    Some(WidgetEvent::Custom(Value::Nil))
                }
                TextEditOutcome::StateOnly => {
                    set_patcher_interaction_state(key, state);
                    Some(WidgetEvent::Custom(Value::Nil))
                }
            }
        }
    }
}

/// Keys typed at a bubble that is showing an answer. Enter sends the typed
/// follow-up as the next turn of the same conversation: the answered exchange
/// is retired into `turns`, which is what gets replayed to the agent, and the
/// bubble goes back to `Pending` in place.
fn handle_agentic_bubble_follow_up_key(
    node: &LayoutNode,
    key: u64,
    mut state: state::PatcherInteractionState,
    bubble_id: String,
    key_event: WidgetKeyEvent,
) -> Option<WidgetEvent> {
    match key_event.code {
        KeyCode::Enter => submit_agentic_bubble_follow_up(node, key, state, &bubble_id),
        KeyCode::Esc => {
            if let Some(bubble) = state.agentic_bubbles.get_mut(&bubble_id) {
                bubble.closing_at = Some(Instant::now());
            }
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        _ => {
            let bubble = state.agentic_bubbles.get_mut(&bubble_id)?;
            match apply_text_entry_key(
                &bubble.follow_up,
                &mut bubble.follow_up_text_state,
                key_event,
                false,
                None,
            )? {
                TextEditOutcome::Changed(new_text) => {
                    bubble.follow_up = new_text;
                    set_patcher_interaction_state(key, state);
                    Some(WidgetEvent::Custom(Value::Nil))
                }
                TextEditOutcome::StateOnly => {
                    set_patcher_interaction_state(key, state);
                    Some(WidgetEvent::Custom(Value::Nil))
                }
            }
        }
    }
}

/// Send a bubble's typed prompt. Shared by Enter and by a click on the prompt
/// box's send chevron, so the two cannot drift.
fn submit_agentic_bubble_prompt(
    node: &LayoutNode,
    key: u64,
    mut state: state::PatcherInteractionState,
    bubble_id: &str,
) -> Option<WidgetEvent> {
    let view_key = active_patcher_view_key(&state);
    let submitted = {
        let bubble = state.agentic_bubbles.get_mut(bubble_id)?;
        let prompt = bubble.prompt.trim().to_string();
        if prompt.is_empty() {
            return Some(WidgetEvent::Custom(Value::Nil));
        }
        bubble.generation = bubble.generation.wrapping_add(1);
        bubble.view_key = view_key;
        if !matches!(bubble.target, AgenticBubbleTarget::ConnectNode { .. }) {
            bubble.macro_name = slug_agentic_macro_name(&prompt);
        }
        bubble.state = AgenticBubbleState::Pending {
            started_at: Instant::now(),
        };
        bubble.clone()
    };
    let payload = agentic_submit_payload(node, &submitted, &state);
    set_patcher_interaction_state(key, state);
    Some(WidgetEvent::Custom(payload))
}

/// Send the follow-up typed under a settled answer as the next turn of the same
/// conversation. Shared by Enter and by a click on the composer's chevron.
fn submit_agentic_bubble_follow_up(
    node: &LayoutNode,
    key: u64,
    mut state: state::PatcherInteractionState,
    bubble_id: &str,
) -> Option<WidgetEvent> {
    let view_key = active_patcher_view_key(&state);
    let submitted = {
        let bubble = state.agentic_bubbles.get_mut(bubble_id)?;
        let follow_up = bubble.follow_up.trim().to_string();
        if follow_up.is_empty() {
            return Some(WidgetEvent::Custom(Value::Nil));
        }
        let answered = match &bubble.state {
            AgenticBubbleState::Answer { text, .. } => Some(text.clone()),
            _ => None,
        };
        if let Some(answer) = answered {
            bubble.turns.push(state::AgenticTurn {
                prompt: bubble.prompt.clone(),
                answer,
            });
        }
        bubble.prompt = follow_up;
        bubble.text_state = Default::default();
        bubble.follow_up.clear();
        bubble.follow_up_text_state = Default::default();
        bubble.generation = bubble.generation.wrapping_add(1);
        bubble.view_key = view_key;
        bubble.state = AgenticBubbleState::Pending {
            started_at: Instant::now(),
        };
        bubble.clone()
    };
    let payload = agentic_submit_payload(node, &submitted, &state);
    set_patcher_interaction_state(key, state);
    Some(WidgetEvent::Custom(payload))
}

/// A left-click that landed on a bubble control drawn in the last frame.
/// Returns the event it raises, or `None` when the click was somewhere else and
/// the patcher's own pointer handling should have it.
fn handle_agentic_send_click(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
) -> Option<WidgetEvent> {
    let button = state::agentic_button_at(local_col, local_row)?;
    let key = patcher_state_key(node);
    let state = get_patcher_interaction_state(key);
    // A bubble that has gone away, or moved on to another state, since the
    // frame that drew the chevron.
    let bubble = state.agentic_bubbles.get(&button.bubble_id)?;
    if bubble.is_dismissed() {
        return None;
    }
    match button.kind {
        state::AgenticButtonKind::SendPrompt => {
            if !matches!(bubble.state, AgenticBubbleState::Editing) {
                return None;
            }
            submit_agentic_bubble_prompt(node, key, state, &button.bubble_id)
        }
        state::AgenticButtonKind::SendFollowUp => {
            if !matches!(bubble.state, AgenticBubbleState::Answer { .. }) {
                return None;
            }
            submit_agentic_bubble_follow_up(node, key, state, &button.bubble_id)
        }
        // The picker itself is the host's: the model is a process-global
        // setting owned well above the patcher, so the widget only asks for it
        // to be opened.
        state::AgenticButtonKind::ChooseModel => Some(WidgetEvent::Custom(map_value(vec![(
            "status",
            Value::Keyword(AGENTIC_CHOOSE_MODEL_STATUS.to_string()),
        )]))),
    }
}

/// `:status` on the event a click on the model chip raises. The host's
/// `on-change` branches on this to open `M-x choose-model`.
pub const AGENTIC_CHOOSE_MODEL_STATUS: &str = "agentic-choose-model";

/// The model agentic bubbles will run on, as the host passed it in. Purely a
/// label: the patcher neither resolves nor validates it.
fn patcher_agent_model_from_props(props: &HashMap<String, Value>) -> Option<String> {
    match props.get("agent-model") {
        Some(Value::Keyword(value)) | Some(Value::String(value)) if !value.trim().is_empty() => {
            Some(value.clone())
        }
        _ => None,
    }
}

/// The settled bubble Escape would dismiss: one showing an answer or an error.
/// A bubble already shrinking out is not a candidate, so a second Escape falls
/// through to the patcher's other Escape handling instead of restarting it.
fn dismissable_agentic_bubble_id(state: &state::PatcherInteractionState) -> Option<String> {
    state
        .agentic_bubbles
        .values()
        .find(|bubble| {
            !bubble.is_dismissed()
                && matches!(
                    bubble.state,
                    AgenticBubbleState::Error { .. } | AgenticBubbleState::Answer { .. }
                )
        })
        .map(|bubble| bubble.id.clone())
}

fn agentic_submit_payload(
    node: &LayoutNode,
    bubble: &state::AgenticBubble,
    state: &state::PatcherInteractionState,
) -> Value {
    let path = prop_str(&node.props, "path").or_else(|| prop_str(&node.props, "file"));
    let intent = match patcher_intent_from_props(&node.props) {
        PatcherIntent::Effect => "effect",
        PatcherIntent::Instrument => "instrument",
    };
    let mut entries = vec![
        ("status", Value::Keyword("agentic-submit".to_string())),
        ("path", Value::String(path.unwrap_or_default())),
        ("intent", Value::Keyword(intent.to_string())),
        ("bubble-id", Value::String(bubble.id.clone())),
        ("generation", Value::Number(bubble.generation as f64)),
        ("prompt", Value::String(bubble.prompt.clone())),
        ("macro-name", Value::String(bubble.macro_name.clone())),
        ("x", Value::Number(bubble.position.0 as f64)),
        ("y", Value::Number(bubble.position.1 as f64)),
    ];
    // Prior turns, flattened to alternating prompt/answer strings so the host
    // can rebuild the conversation without a nested-map decoder.
    if !bubble.turns.is_empty() {
        entries.push((
            "history",
            Value::List(
                bubble
                    .turns
                    .iter()
                    .flat_map(|turn| {
                        [
                            Rc::new(RefCell::new(Value::String(turn.prompt.clone()))),
                            Rc::new(RefCell::new(Value::String(turn.answer.clone()))),
                        ]
                    })
                    .collect(),
            ),
        ));
    }
    match &bubble.target {
        AgenticBubbleTarget::CreateMacro => {
            entries.push(("target", Value::Keyword("create-macro".to_string())));
        }
        AgenticBubbleTarget::EditMacro {
            instance_node_id,
            macro_name,
            params,
            source,
        } => {
            entries.push(("target", Value::Keyword("edit-macro".to_string())));
            entries.push(("target-node-id", Value::String(instance_node_id.clone())));
            entries.push(("existing-macro-name", Value::String(macro_name.clone())));
            entries.push(("existing-macro-params", Value::String(params.join(" "))));
            entries.push(("existing-macro-source", Value::String(source.clone())));
        }
        AgenticBubbleTarget::ConnectNode {
            instance_node_id,
            subject,
        } => {
            entries.push(("target", Value::Keyword("connect-node".to_string())));
            entries.push(("target-node-id", Value::String(instance_node_id.clone())));
            entries.push((
                "connect-context",
                Value::String(
                    connect_context_for_node(node, state, instance_node_id, subject)
                        .unwrap_or_default(),
                ),
            ));
        }
    }
    map_value(entries)
}

/// The §5 context payload for a connect bubble, assembled fresh at submit so a
/// retry sees the patch as it is now.
fn connect_context_for_node(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
    instance_node_id: &str,
    subject: &ConnectSubject,
) -> Option<String> {
    let (_, root_patch) = load_patch_from_props(&node.props).ok()?;
    let view_key = active_patcher_view_key(state);
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, &view_key);
    Some(connect::connect_context(&patch, instance_node_id, subject))
}

fn open_agentic_bubble_for_context(
    node: &LayoutNode,
    key: u64,
    state: &mut state::PatcherInteractionState,
) -> Option<String> {
    let macro_target = selected_macro_target(node, state);
    if matches!(macro_target, SelectedMacroTarget::Ambiguous) {
        return None;
    }
    match macro_target {
        SelectedMacroTarget::Edit {
            instance_node_id,
            macro_name,
            params,
            source,
            position,
        } => Some(allocate_agentic_bubble_with_target(
            state,
            position,
            AgenticBubbleTarget::EditMacro {
                instance_node_id,
                macro_name,
                params,
                source,
            },
        )),
        SelectedMacroTarget::None => {
            let pan_state = state::get_patcher_pan_state(key);
            let position = state.last_pointer_model_position.unwrap_or_else(|| {
                geometry::screen_to_model(
                    node.rect,
                    &pan_state,
                    (node.rect.width * 0.5, node.rect.height * 0.5),
                )
            });
            Some(allocate_agentic_bubble(state, position))
        }
        SelectedMacroTarget::Ambiguous => None,
    }
}

/// The single selected node a connect bubble would wire up, its subject
/// (spec §5.2) and where the bubble opens. `None` unless exactly one node is
/// selected, which leaves Cmd+Shift+K unconsumed.
fn selected_connect_target(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
) -> Option<(String, ConnectSubject, (f32, f32))> {
    let (path, root_patch) = load_patch_from_props(&node.props).ok()?;
    let view_key = active_patcher_view_key(state);
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, &view_key);
    let selected = patch
        .nodes
        .iter()
        .filter(|patch_node| state.selected_nodes.contains(&patch_node.id))
        .collect::<Vec<_>>();
    let [patch_node] = selected.as_slice() else {
        return None;
    };
    if patch_node.kind == NodeKind::Comment {
        return None;
    }
    let subject = if patch_node.kind == NodeKind::MacroInstance {
        let macro_name = patch_node.op.clone();
        let params = resolve_macro_params(&root_patch, state, &macro_name);
        let source = resolve_macro_source(&path, state, &macro_name).unwrap_or_default();
        ConnectSubject::Macro {
            name: macro_name,
            params,
            source,
        }
    } else {
        ConnectSubject::Operator {
            op: patch_node.op.clone(),
        }
    };
    Some((patch_node.id.clone(), subject, patch_node.position))
}

enum SelectedMacroTarget {
    None,
    Ambiguous,
    Edit {
        instance_node_id: String,
        macro_name: String,
        params: Vec<String>,
        source: String,
        position: (f32, f32),
    },
}

fn selected_macro_target(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
) -> SelectedMacroTarget {
    let Ok((path, root_patch)) = load_patch_from_props(&node.props) else {
        return SelectedMacroTarget::None;
    };
    let view_key = active_patcher_view_key(state);
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, &view_key);
    let selected = patch
        .nodes
        .iter()
        .filter(|patch_node| {
            state.selected_nodes.contains(&patch_node.id)
                && patch_node.kind == NodeKind::MacroInstance
        })
        .collect::<Vec<_>>();
    let [patch_node] = selected.as_slice() else {
        return if selected.is_empty() {
            SelectedMacroTarget::None
        } else {
            SelectedMacroTarget::Ambiguous
        };
    };
    let macro_name = patch_node.op.clone();
    let params = resolve_macro_params(&root_patch, state, &macro_name);
    let Some(source) = resolve_macro_source(&path, state, &macro_name) else {
        return SelectedMacroTarget::None;
    };
    SelectedMacroTarget::Edit {
        instance_node_id: patch_node.id.clone(),
        macro_name,
        params,
        source,
        position: patch_node.position,
    }
}

/// A macro's `defmacro` source: session-created first, then this file, then the
/// shared library.
///
/// The library fallback is what makes a library macro addressable at all. Its
/// definition is imported rather than written here, so scanning this file's text
/// misses it — and a miss reads as "no macro is selected", which silently
/// downgrades Cmd+K on a library macro into the create-a-new-macro flow.
fn resolve_macro_source(
    path: &Path,
    state: &state::PatcherInteractionState,
    macro_name: &str,
) -> Option<String> {
    state
        .edit_state
        .created_macros
        .get(macro_name)
        .and_then(|edit| edit.source.clone())
        .or_else(|| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|source| macro_source(&source, macro_name))
        })
        .or_else(|| library_macro_package(macro_name).map(|package| package.source.clone()))
}

/// Parameter names for a macro, falling back to the library for the same reason
/// `resolve_macro_source` does.
fn resolve_macro_params(
    root_patch: &Patch,
    state: &state::PatcherInteractionState,
    macro_name: &str,
) -> Vec<String> {
    state::patch_with_created_macros(root_patch.clone(), state)
        .macros
        .iter()
        .find(|macro_patch| macro_patch.name == macro_name)
        .map(|macro_patch| macro_patch.params.clone())
        .or_else(|| library_macro_package(macro_name).map(|package| package.params.clone()))
        .unwrap_or_default()
}

fn library_macro_package(macro_name: &str) -> Option<crate::defmacro_library::DefmacroPackage> {
    let root = crate::defmacro_library::default_library_root()?;
    let (_, library) = cached_defmacro_library(&root);
    library.packages().get(macro_name).cloned()
}

/// Whether `macro_name` is defined in the shared library rather than in `path`.
/// A library macro is shared by every patch that imports it, so it cannot be
/// edited in place from here.
fn macro_is_library_only(
    path: &Path,
    state: &state::PatcherInteractionState,
    macro_name: &str,
) -> bool {
    if state.edit_state.created_macros.contains_key(macro_name) {
        return false;
    }
    let defined_here = std::fs::read_to_string(path)
        .ok()
        .and_then(|source| macro_source(&source, macro_name))
        .is_some();
    !defined_here && library_macro_package(macro_name).is_some()
}

fn macro_source(source: &str, macro_name: &str) -> Option<String> {
    let tokens = Parser::new(source.to_string()).parse().ok()?;
    let exprs = ASTParser::new(tokens).parse().ok()?;
    exprs.into_iter().find_map(|expr| {
        let Expression::List(items) = &expr else {
            return None;
        };
        match items.as_slice() {
            [Expression::Symbol(head), Expression::Symbol(name), ..]
                if head == "defmacro" && name == macro_name =>
            {
                Some(format_expression(&expr))
            }
            _ => None,
        }
    })
}

fn slug_agentic_macro_name(prompt: &str) -> String {
    let mut out = String::from("agentic");
    let mut last_dash = false;
    for ch in prompt.chars().flat_map(char::to_lowercase).take(64) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out == "agentic" {
        out.push_str("-macro");
    }
    out
}


/// Every patcher command a key can name. Bound from Lisp in
/// content/ui/patcher.lisp; `default_patcher_binding` is the checked-in copy
/// of those defaults that tests drive.
pub const PATCHER_COMMANDS: &[&str] = &[
    "create-below",
    "create-comment",
    "connect-last-two",
    "undo",
    "redo",
    "copy",
    "paste",
    "encapsulate",
    "toggle-cable-style",
    "retry-bubble",
    "dismiss-bubble",
    "open-bubble",
    "connect-bubble",
    "open-macro",
    "view-back",
    "view-forward",
    "fork-macro",
    "edit-node",
    "delete-selection",
    "accept-suggestions",
    "insert-probe",
    "insert-scope",
    "insert-spectrogram",
    "show-as-scope",
    "show-as-spectrogram",
    "show-as-number",
];

/// The default key for each command, as `(key, command)` with `P-` standing
/// for the platform's primary shortcut modifier (Cmd on macOS, Ctrl
/// elsewhere) and `P-S-` for primary plus Shift. Key names follow the
/// editor's `key_str`: RET, UP, BS, ESC, Tab, Delete, lowercase letters.
pub const DEFAULT_PATCHER_BINDINGS: &[(&str, &str)] = &[
    ("P-RET", "create-below"),
    ("P-UP", "connect-last-two"),
    ("P-z", "undo"),
    ("P-S-z", "redo"),
    ("P-c", "copy"),
    ("P-v", "paste"),
    ("P-e", "encapsulate"),
    ("P-y", "toggle-cable-style"),
    ("P-r", "retry-bubble"),
    ("P-k", "open-bubble"),
    ("P-S-k", "connect-bubble"),
    ("RET", "open-macro"),
    ("P-LEFT", "view-back"),
    ("P-RIGHT", "view-forward"),
    ("ESC", "dismiss-bubble"),
    ("BS", "delete-selection"),
    ("Delete", "delete-selection"),
    ("Tab", "accept-suggestions"),
    // The Ctrl spellings kept working on macOS alongside Cmd for these five,
    // so they stay bound; on other platforms they duplicate the P- rows.
    ("C-z", "undo"),
    ("C-S-z", "redo"),
    ("C-c", "copy"),
    ("C-v", "paste"),
    ("C-e", "encapsulate"),
    // The clipboard chord off macOS (ui/platform.rs), which Edit >
    // Copy/Paste send to a focused patcher there.
    ("C-S-c", "copy"),
    ("C-S-v", "paste"),
];

/// Resolve a `P-` pattern from `DEFAULT_PATCHER_BINDINGS` to the editor's
/// `key_str` spelling on this platform. `key_str` orders modifiers
/// C-, M-, S-, s-, so Cmd+Shift is `S-s-` while Ctrl+Shift is `C-S-`.
pub fn resolve_default_binding_key(pattern: &str) -> String {
    let macos = crate::ui::platform::CURRENT_SHORTCUT_PLATFORM
        == crate::ui::platform::ShortcutPlatform::MacOS;
    if let Some(rest) = pattern.strip_prefix("P-S-") {
        return format!("{}{rest}", if macos { "S-s-" } else { "C-S-" });
    }
    if let Some(rest) = pattern.strip_prefix("P-") {
        return format!("{}{rest}", if macos { "s-" } else { "C-" });
    }
    pattern.to_string()
}

/// The command the default table binds to `key`, spelled as `key_str` spells
/// it. Tests use this to drive commands the way the Lisp table would.
pub fn default_patcher_binding(key: &str) -> Option<&'static str> {
    DEFAULT_PATCHER_BINDINGS
        .iter()
        .find(|(pattern, _)| resolve_default_binding_key(pattern) == key)
        .map(|(_, command)| *command)
}

thread_local! {
    /// Key → command, keyed by the editor's `key_str` spelling. Filled from
    /// content/ui/patcher.lisp at startup and by user init files.
    static PATCHER_KEY_BINDINGS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// Bind `pattern` (a `key_str` spelling, or a `P-`/`P-S-` pattern for the
/// platform's primary modifier) to a named command.
pub fn bind_patcher_key(pattern: &str, command: &str) -> Result<(), String> {
    if !PATCHER_COMMANDS.contains(&command) {
        return Err(format!(
            "unknown patcher command '{command}' (one of: {})",
            PATCHER_COMMANDS.join(", ")
        ));
    }
    let key = resolve_default_binding_key(pattern);
    PATCHER_KEY_BINDINGS_LOADED.with(|loaded| loaded.set(true));
    PATCHER_KEY_BINDINGS.with(|cell| {
        cell.borrow_mut().insert(key, command.to_string());
    });
    Ok(())
}

pub fn unbind_patcher_key(pattern: &str) {
    let key = resolve_default_binding_key(pattern);
    PATCHER_KEY_BINDINGS_LOADED.with(|loaded| loaded.set(true));
    PATCHER_KEY_BINDINGS.with(|cell| {
        cell.borrow_mut().remove(&key);
    });
}

thread_local! {
    /// Set once Lisp has written the binding table (bind or unbind). From
    /// then on the table is the only source, so an unbound key stays unbound
    /// instead of reviving its checked-in default.
    static PATCHER_KEY_BINDINGS_LOADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The command `key` (a `key_str` spelling) runs: the Lisp table's binding,
/// or, only before content/ui/patcher.lisp has written that table (a test
/// without Lisp), the checked-in default.
pub fn bound_patcher_command(key: &str) -> Option<String> {
    if PATCHER_KEY_BINDINGS_LOADED.with(|loaded| loaded.get()) {
        return patcher_binding_for_key(key);
    }
    patcher_binding_for_key(key).or_else(|| default_patcher_binding(key).map(str::to_string))
}

/// The command bound to `key` (a `key_str` spelling), if any.
pub fn patcher_binding_for_key(key: &str) -> Option<String> {
    PATCHER_KEY_BINDINGS.with(|cell| cell.borrow().get(key).cloned())
}

/// Every current binding as `(key, command)`, sorted by key.
pub fn patcher_key_bindings() -> Vec<(String, String)> {
    let mut bindings = PATCHER_KEY_BINDINGS.with(|cell| {
        cell.borrow()
            .iter()
            .map(|(key, command)| (key.clone(), command.clone()))
            .collect::<Vec<_>>()
    });
    bindings.sort();
    bindings
}

thread_local! {
    /// The patcher that last refused a key. The editor's :on-focus-key
    /// callback fires synchronously right after that refusal, so this is the
    /// node `patcher-command` acts on.
    static FOCUS_KEY_TARGET: RefCell<Option<LayoutNode>> = const { RefCell::new(None) };
}

fn record_focus_key_target(node: &LayoutNode) {
    FOCUS_KEY_TARGET.with(|cell| *cell.borrow_mut() = Some(node.clone()));
}

/// Point `patcher-command` at the focused patcher the editor is about to
/// hand a key to through `:on-focus-key`. The widget records itself when it
/// refuses a key, but some refusals (a bubble's prompt passing on Tab, the
/// editor keeping Space from a non-text widget) happen before that, and the
/// target must never be a patcher an earlier key or right-click left behind.
pub fn set_focus_key_target(node: &LayoutNode) {
    if node.widget_type == "patcher" {
        record_focus_key_target(node);
    }
}

thread_local! {
    /// Widget outputs (the patcher's :on-change callback and its payload)
    /// produced by commands run from Lisp. A native cannot invoke Lisp, so the
    /// editor drains these right after the :on-focus-key callback returns.
    static PENDING_COMMAND_OUTPUTS: RefCell<Vec<super::EventOutput>> = const { RefCell::new(Vec::new()) };
}

/// Queue `event`'s widget output for `node` like a Lisp-run command's: the
/// editor delivers it after the current widget callback returns.
fn queue_patcher_command_output(node: &LayoutNode, event: WidgetEvent) {
    if let Some(output) = PATCHER_WIDGET.handle_event(node, event) {
        PENDING_COMMAND_OUTPUTS.with(|cell| cell.borrow_mut().push(output));
    }
}

pub fn take_pending_patcher_command_outputs() -> Vec<super::EventOutput> {
    PENDING_COMMAND_OUTPUTS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

thread_local! {
    /// Why the last command did nothing, for the user: a refusal that would
    /// otherwise look like a dead key.
    static PENDING_COMMAND_NOTICE: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn take_pending_patcher_command_notice() -> Option<String> {
    PENDING_COMMAND_NOTICE.with(|cell| cell.borrow_mut().take())
}

/// Run the command bound to `key` against the patcher that last refused a
/// key. `false` when nothing is bound, no patcher is waiting, or the command
/// does not apply, so the Lisp handler can let the key fall through.
pub fn run_focus_key_patcher_key(key: &str) -> bool {
    patcher_binding_for_key(key).is_some_and(|command| run_focus_key_patcher_command(&command))
}

pub fn run_focus_key_patcher_command(name: &str) -> bool {
    let Some(node) = FOCUS_KEY_TARGET.with(|cell| cell.borrow().clone()) else {
        return false;
    };
    let Some(event) = run_patcher_command(&node, name) else {
        return false;
    };
    if let Some(output) = PATCHER_WIDGET.handle_event(&node, event) {
        PENDING_COMMAND_OUTPUTS.with(|cell| cell.borrow_mut().push(output));
    }
    true
}

/// Run a named command against `node`. `None` means the command does not
/// apply right now (nothing selected, no bubble to retry, an edit open where
/// the command needs none), so a key bound to it falls through untouched.
/// `Some` is the widget event a key press would have produced.
pub fn run_patcher_command(node: &LayoutNode, name: &str) -> Option<WidgetEvent> {
    let key = patcher_state_key(node);
    let mut state = get_patcher_interaction_state(key);
    let view_key = active_patcher_view_key(&state);
    if let Ok((path, _)) = load_patch_from_props(&node.props) {
        state::register_patcher_path_key(path, key);
    }
    if editing_agentic_bubble_id(&state).is_some() {
        return None;
    }
    match name {
        "create-below" => {
            let committed = commit_active_patcher_text_edit(node, &mut state, &view_key);
            if committed {
                // Flush the committed text edit as its own undo step
                // before the next created node opens a fresh gesture.
                set_patcher_interaction_state(key, state.clone());
            }
            create_patcher_node_below_anchor(node, &mut state, &view_key);
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(committed))
        }
        "create-comment" => {
            let committed = commit_active_patcher_text_edit(node, &mut state, &view_key);
            if committed {
                set_patcher_interaction_state(key, state.clone());
            }
            create_patcher_comment_at_pointer(node, &mut state, &view_key);
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(committed))
        }
        "connect-last-two" => {
            let committed = commit_active_patcher_text_edit(node, &mut state, &view_key);
            if committed {
                set_patcher_interaction_state(key, state.clone());
            }
            let connected = connect_last_touched_nodes(node, &mut state, &view_key);
            if (committed || connected)
                && let Some(patch) = debug_patch_for_state(node, &state, &view_key)
            {
                debug_log_patch_lisp(&view_key, &patch);
            }
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(committed || connected))
        }
        _ if state.text_edit.is_some() => None,
        // Graph-level undo/redo. The app-level sequencer history shortcut
        // yields to a focused patcher (input.rs sequencer_history_shortcut).
        "undo" | "redo" if state.drag.is_none() => {
            if apply_patcher_history_step(key, &mut state, name == "redo") {
                if let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                    debug_log_patch_lisp(&view_key, &patch);
                }
                set_patcher_interaction_state_without_history(key, state);
                Some(patcher_semantic_event(true))
            } else {
                None
            }
        }
        "copy" if !state.selected_nodes.is_empty() => {
            copy_selected_patcher_nodes(node, &state, &view_key)
                .then_some(WidgetEvent::Custom(Value::Nil))
        }
        // Encapsulate the selection into a new local defmacro.
        "encapsulate" if !state.selected_nodes.is_empty() && state.drag.is_none() => {
            let result = encapsulate::encapsulate_patcher_selection_result(node, &mut state, &view_key);
            if let Err(refusal) = &result {
                PENDING_COMMAND_NOTICE.with(|cell| *cell.borrow_mut() = Some(refusal.message().to_string()));
            }
            let changed = result.is_ok();
            if changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                debug_log_patch_lisp(&view_key, &patch);
            }
            if changed {
                set_patcher_interaction_state(key, state);
            }
            Some(patcher_semantic_event(changed))
        }
        "paste" => {
            let changed = paste_patcher_clipboard(node, &mut state, &view_key);
            if changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                debug_log_patch_lisp(&view_key, &patch);
            }
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(changed))
        }
        "toggle-cable-style" if state.selected_cable.is_some() => {
            if toggle_selected_cable_segmented(node, &mut state, &view_key) {
                set_patcher_interaction_state(key, state);
                Some(patcher_widget_event(PatcherChangeKind::Layout))
            } else {
                None
            }
        }
        "retry-bubble" => {
            let bubble_id = state
                .agentic_bubbles
                .values()
                .find(|bubble| {
                    !bubble.is_dismissed()
                        && matches!(bubble.state, AgenticBubbleState::Error { .. })
                })
                .map(|bubble| bubble.id.clone())?;
            let retried = {
                let bubble = state.agentic_bubbles.get_mut(&bubble_id)?;
                bubble.generation = bubble.generation.wrapping_add(1);
                // The context is rebuilt from the view the retry is
                // fired in, so the recorded view moves with it.
                bubble.view_key = view_key;
                bubble.state = AgenticBubbleState::Pending {
                    started_at: Instant::now(),
                };
                bubble.clone()
            };
            let payload = agentic_submit_payload(node, &retried, &state);
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(payload))
        }
        "dismiss-bubble" => {
            // Kept in the map so it can shrink out; `is_dismissed`
            // makes it invisible to everything else from here.
            let bubble_id = dismissable_agentic_bubble_id(&state)?;
            if let Some(bubble) = state.agentic_bubbles.get_mut(&bubble_id) {
                bubble.closing_at = Some(Instant::now());
            }
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        // Ask the agent to wire the selected node into the surrounding
        // patch (docs/patcher-agentic-connect-spec.md §2).
        "connect-bubble" => {
            let (instance_node_id, subject, position) = selected_connect_target(node, &state)?;
            allocate_agentic_bubble_with_target(
                &mut state,
                position,
                AgenticBubbleTarget::ConnectNode {
                    instance_node_id,
                    subject,
                },
            );
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        "open-bubble" => {
            open_agentic_bubble_for_context(node, key, &mut state)?;
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        "open-macro" => {
            if !open_selected_macro_node(node, &mut state) {
                return None;
            }
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        "view-back" | "view-forward" if state.text_edit.is_none() && state.drag.is_none() => {
            let step = if name == "view-back" { -1 } else { 1 };
            if !interaction::step_patcher_view(node, key, &mut state, step) {
                return None;
            }
            Some(WidgetEvent::Custom(Value::Nil))
        }
        // Give the patch its own copy of a library macro: the selected
        // instance's, or the one whose view is open.
        "fork-macro" => {
            let (_, root_patch) = load_patch_from_props(&node.props).ok()?;
            let name = forkable_library_macro(&root_patch, &state, &view_key)?;
            state.edit_state.forked_macros.insert(name);
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(true))
        }
        // Open the single selected node's text with its name selected — the
        // context menu's Rename / Edit. Committing a new name on a macro
        // instance renames the defmacro.
        "edit-node" if state.selected_nodes.len() == 1 && state.drag.is_none() => {
            let node_id = state.selected_nodes.iter().next().cloned()?;
            let (_, root_patch) = load_patch_from_props(&node.props).ok()?;
            let patch = active_patcher_patch(&root_patch, &state);
            let patch = patch_with_interaction_state(patch, &state, &view_key);
            if !begin_patcher_node_text_edit(
                node,
                &mut state,
                &view_key,
                &patch,
                &node_id,
                NodeTextCaret::SelectOp,
            ) {
                return None;
            }
            set_patcher_interaction_state(key, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
        "delete-selection" if state.selected_tie.is_some() => {
            let tie_id = state.selected_tie.take()?;
            let patch = debug_patch_for_state(node, &state, &view_key)?;
            let changed = ties::remove_tie(&mut state, &view_key, &patch, tie_id);
            set_patcher_interaction_state(key, state);
            changed.then(|| patcher_widget_event(PatcherChangeKind::Layout))
        }
        "delete-selection" if state.selected_cable.is_some() => {
            let cable_id = state.selected_cable.clone()?;
            let changed = delete_connection_edit_or_mark_deleted(&mut state, &view_key, &cable_id);
            state.drag = None;
            if changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                debug_log_patch_lisp(&view_key, &patch);
            }
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(changed))
        }
        "delete-selection" if !state.selected_nodes.is_empty() => {
            let changed = delete_selected_nodes(&mut state, &view_key);
            if changed {
                prune_unreferenced_created_macros(&mut state);
            }
            if changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                debug_log_patch_lisp(&view_key, &patch);
            }
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(changed))
        }
        "accept-suggestions" => jev::accept_all_ghosts(node),
        // Splice a probe into the selected cable (the context menu's Insert
        // Probe / Scope / Spectrogram), or rewrite the selected probe's
        // `@view` keeping its `@id` (Show as …; docs/patcher-probes-spec.md
        // §6.2).
        "insert-probe" | "insert-scope" | "insert-spectrogram" | "show-as-number"
        | "show-as-scope" | "show-as-spectrogram"
            if state.drag.is_none() =>
        {
            let view = match name {
                "insert-scope" | "show-as-scope" => ProbeView::Scope,
                "insert-spectrogram" | "show-as-spectrogram" => ProbeView::Spectrogram,
                _ => ProbeView::Number,
            };
            let changed = if name.starts_with("insert-") {
                probe::insert_probe_on_selected_cable(node, &mut state, &view_key, view)
            } else {
                probe::set_selected_probe_view(node, &mut state, &view_key, view)
            };
            if !changed {
                return None;
            }
            if let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
                debug_log_patch_lisp(&view_key, &patch);
            }
            set_patcher_interaction_state(key, state);
            Some(patcher_semantic_event(true))
        }
        _ => None,
    }
}

/// The `:on-right-click` payload: the generic pointer event plus what sits
/// under the pointer at the current view level — `:node` (id, op, kind,
/// label, whether it is a macro instance) or nil, `:cable` (connection id) or
/// nil, `:selected` (how many nodes are selected after the click) and
/// `:ghosts` (whether Jev suggestions are showing). A right-click on an
/// unselected node selects just it, so the menu's commands act on what the
/// user pointed at; it also becomes the `patcher-command` target.
pub(super) fn patcher_context_menu_info(
    node: &LayoutNode,
    modifiers: KeyModifiers,
    local_col: f32,
    local_row: f32,
) -> Value {
    let info = super::pointer_event_info("right-click", modifiers, node, local_col, local_row);
    let Value::Map(mut info) = info else {
        return info;
    };
    let key = patcher_state_key(node);
    record_focus_key_target(node);
    let mut hit_node = Value::Nil;
    let mut hit_cable = Value::Nil;
    if let Some((patch, pan_state, view_key)) = interaction::load_interactive_patch_for_node(node) {
        let mut state = get_patcher_interaction_state(key);
        let ordered = state::ordered_patch_nodes(&patch, &state, &view_key);
        if let Some(node_id) = geometry::hit_patcher_node(
            &patch,
            &ordered,
            node.rect,
            &pan_state,
            local_col,
            local_row,
        ) {
            if !state.selected_nodes.contains(&node_id) {
                state.selected_nodes.clear();
                state.selected_nodes.insert(node_id.clone());
                state.selected_cable = None;
            }
            if let Some(patch_node) = patch.nodes.iter().find(|candidate| candidate.id == node_id) {
                hit_node = map_value(vec![
                    ("id", Value::String(patch_node.id.clone())),
                    ("op", Value::String(patch_node.op.clone())),
                    ("kind", Value::String(format!("{:?}", patch_node.kind))),
                    ("label", Value::String(display::node_display_label(patch_node))),
                    (
                        "macro?",
                        Value::Bool(patch_node.kind == NodeKind::MacroInstance),
                    ),
                    // A comment has no ports: nothing for the agent to wire.
                    (
                        "comment?",
                        Value::Bool(patch_node.kind == NodeKind::Comment),
                    ),
                    // An instance of a library macro the patch has not forked:
                    // the menu offers Fork into Patch.
                    (
                        "library-macro?",
                        Value::Bool(
                            patch_node.kind == NodeKind::MacroInstance
                                && load_patch_from_props(&node.props).is_ok_and(|(_, root)| {
                                    root.macros.iter().any(|macro_patch| {
                                        macro_patch.name == patch_node.op
                                            && is_unforked_library_macro(macro_patch, &state)
                                    })
                                }),
                        ),
                    ),
                    // `number` / `scope` / … for a probe, nil otherwise: the
                    // menu offers the other view.
                    (
                        "probe-view",
                        if probe::is_probe_node(patch_node) {
                            Value::String(probe::probe_node_view_text(patch_node))
                        } else {
                            Value::Nil
                        },
                    ),
                ]);
            }
        } else {
            let input_indices = geometry::patch_input_indices(&patch);
            let input_slot_counts = geometry::patch_input_slot_counts(&patch, &input_indices);
            let output_counts = geometry::patch_output_counts(&patch);
            if let Some(cable_id) = geometry::hit_patcher_cable(
                &patch,
                node.rect,
                &pan_state,
                &input_indices,
                &input_slot_counts,
                &output_counts,
                local_col,
                local_row,
            ) {
                state.selected_nodes.clear();
                state.selected_cable = Some(cable_id.clone());
                hit_cable = Value::String(cable_id);
            }
        }
        let selected = state.selected_nodes.len();
        let ghosts = state
            .jev
            .as_ref()
            .is_some_and(|jev| !jev.cables.is_empty());
        set_patcher_interaction_state(key, state);
        info.insert(
            "selected".to_string(),
            Rc::new(RefCell::new(Value::Number(selected as f64))),
        );
        info.insert("ghosts".to_string(), Rc::new(RefCell::new(Value::Bool(ghosts))));
    }
    info.insert("node".to_string(), Rc::new(RefCell::new(hit_node)));
    info.insert("cable".to_string(), Rc::new(RefCell::new(hit_cable)));
    Value::Map(info)
}

/// The key bound to `command`, for menu shortcut hints. A command bound
/// under both the platform-primary chord and a legacy Ctrl duplicate reports
/// the primary one (Cmd on macOS); otherwise the first key in sorted order.
pub fn patcher_key_for_command(command: &str) -> Option<String> {
    let keys = patcher_key_bindings()
        .into_iter()
        .filter(|(_, bound)| bound == command)
        .map(|(key, _)| key)
        .collect::<Vec<_>>();
    let primary = DEFAULT_PATCHER_BINDINGS
        .iter()
        .filter(|(pattern, bound)| *bound == command && pattern.starts_with("P-"))
        .map(|(pattern, _)| resolve_default_binding_key(pattern))
        .find(|key| keys.contains(key));
    primary.or_else(|| keys.into_iter().next())
}

/// Render a `key_str` spelling ("s-c", "C-S-z", "RET") as a menu shortcut
/// label in the platform's notation: "⌘C" / "⌃⇧Z" on macOS, "Ctrl+Shift+Z"
/// elsewhere.
pub fn patcher_key_label(key: &str) -> String {
    let macos = crate::ui::platform::CURRENT_SHORTCUT_PLATFORM
        == crate::ui::platform::ShortcutPlatform::MacOS;
    let mut rest = key;
    let mut label = String::new();
    loop {
        let modifier = match rest.get(..2) {
            Some("C-") if rest.len() > 2 => if macos { "⌃" } else { "Ctrl+" },
            Some("M-") if rest.len() > 2 => if macos { "⌥" } else { "Alt+" },
            Some("S-") if rest.len() > 2 => if macos { "⇧" } else { "Shift+" },
            Some("s-") if rest.len() > 2 => if macos { "⌘" } else { "Super+" },
            _ => break,
        };
        label.push_str(modifier);
        rest = &rest[2..];
    }
    let name = match rest {
        "RET" => if macos { "↩" } else { "Enter" }.to_string(),
        "UP" => "↑".to_string(),
        "DOWN" => "↓".to_string(),
        "LEFT" => "←".to_string(),
        "RIGHT" => "→".to_string(),
        "BS" => if macos { "⌫" } else { "Backspace" }.to_string(),
        "Delete" => if macos { "⌦" } else { "Delete" }.to_string(),
        "ESC" => "Esc".to_string(),
        "SPC" => "Space".to_string(),
        other => other.to_uppercase(),
    };
    label.push_str(&name);
    label
}

fn patcher_widget_event(change: PatcherChangeKind) -> WidgetEvent {
    match change {
        PatcherChangeKind::None => WidgetEvent::Custom(Value::Nil),
        PatcherChangeKind::Layout => WidgetEvent::Custom(Value::Keyword("layout-change".into())),
        PatcherChangeKind::Semantic => {
            WidgetEvent::Custom(Value::Keyword("semantic-change".into()))
        }
    }
}

fn patcher_semantic_event(changed: bool) -> WidgetEvent {
    patcher_widget_event(if changed {
        PatcherChangeKind::Semantic
    } else {
        PatcherChangeKind::None
    })
}

fn patcher_change_output(node: &LayoutNode, payload: Value) -> Option<super::EventOutput> {
    let callback = node.props.get("on-change")?.clone();
    Some(super::EventOutput {
        callback,
        args: vec![payload],
    })
}

fn patcher_layout_payload(node: &LayoutNode) -> Value {
    let path = prop_str(&node.props, "path").or_else(|| prop_str(&node.props, "file"));
    let key = patcher_state_key(node);
    let state = get_patcher_interaction_state(key);
    let Some(path_str) = path else {
        return map_value(vec![
            ("status", Value::Keyword("invalid".to_string())),
            (
                "diagnostic",
                Value::String("patcher requires :path".to_string()),
            ),
        ]);
    };
    let path_buf = PathBuf::from(&path_str);
    let root_patch = match load_patch_from_props(&node.props) {
        Ok((_, patch)) => patch,
        Err(error) => {
            return map_value(vec![
                ("status", Value::Keyword("invalid".to_string())),
                ("path", Value::String(path_str)),
                (
                    "diagnostic",
                    Value::String(format!("failed to load patch for layout: {error}")),
                ),
            ]);
        }
    };
    // Key the layout by the emitted source's node ids, exactly like the
    // writeback payload (see `PatcherPreviewRequest::prepare_layout`). Only
    // when the edited patch cannot be generated — and so has no canonical
    // source to agree with — fall back to the live model's interaction ids.
    let layout = PatcherPreviewRequest::capture(node)
        .and_then(PatcherPreviewRequest::prepare_layout)
        .or_else(|_| sidecar::current_layout_json(&root_patch, &state));
    match layout {
        Ok(layout) => map_value(vec![
            ("status", Value::Keyword("layout".to_string())),
            ("path", Value::String(path_str)),
            ("layout", Value::String(layout)),
        ]),
        Err(error) => map_value(vec![
            ("status", Value::Keyword("invalid".to_string())),
            ("path", Value::String(path_str)),
            (
                "diagnostic",
                Value::String(format!(
                    "failed to build layout sidecar for '{}': {error}",
                    path_buf.display()
                )),
            ),
        ]),
    }
}

fn defmacro_library_root_for_props(props: &HashMap<String, Value>) -> Option<PathBuf> {
    prop_str(props, "defmacro-library-root")
        .map(PathBuf::from)
        .or_else(crate::defmacro_library::default_library_root)
}

struct LibraryCacheEntry {
    fingerprint: u64,
    root_mtime: Option<std::time::SystemTime>,
    checked_at: std::time::Instant,
    library: std::sync::Arc<DefmacroLibrary>,
}

const DEFMACRO_LIBRARY_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

pub fn invalidate_defmacro_library_cache() {
    DEFMACRO_LIBRARY_CACHE.with(|cache| cache.borrow_mut().clear());
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct MaterializedPatchKey {
    state_key: u64,
    root_version: u64,
    patch_revision: u64,
}

struct MaterializedPatchEntry {
    view_key: String,
    patch: std::sync::Arc<Patch>,
}

const MATERIALIZED_PATCH_CACHE_LIMIT: usize = 32;

thread_local! {
    static DEFMACRO_LIBRARY_CACHE: RefCell<HashMap<PathBuf, LibraryCacheEntry>> =
        RefCell::new(HashMap::new());
    static PATCH_LOAD_CACHE: RefCell<HashMap<PatchCacheKey, PatchCacheEntry>> =
        RefCell::new(HashMap::new());
    static MATERIALIZED_PATCH_CACHE: RefCell<HashMap<MaterializedPatchKey, MaterializedPatchEntry>> =
        RefCell::new(HashMap::new());
}

/// Cheap content stamp for a library root: hashes file names and mtimes one
/// level deep so edits to package sources invalidate the cache without
/// re-reading any file contents.
fn defmacro_library_fingerprint(root: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let stamp_entry = |path: &Path, hasher: &mut std::collections::hash_map::DefaultHasher| {
        path.hash(hasher);
        if let Ok(meta) = std::fs::metadata(path)
            && let Ok(modified) = meta.modified()
        {
            modified.hash(hasher);
        }
    };
    if let Ok(entries) = std::fs::read_dir(root) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            stamp_entry(&path, &mut hasher);
            if path.is_dir()
                && let Ok(children) = std::fs::read_dir(&path)
            {
                let mut child_paths: Vec<PathBuf> =
                    children.flatten().map(|entry| entry.path()).collect();
                child_paths.sort();
                for child in child_paths {
                    stamp_entry(&child, &mut hasher);
                }
            }
        }
    }
    hasher.finish()
}

/// Library macro entry for the patch editor's sidebar. `imports` are the
/// package's own `use-defmacro` dependencies so the sidebar can nest library
/// call chains; `tags` come from `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroLibrarySidebarEntry {
    pub name: String,
    pub params: Vec<String>,
    pub outputs: Vec<String>,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub imports: Vec<String>,
}

pub fn macro_library_sidebar_entries() -> Vec<MacroLibrarySidebarEntry> {
    let Some(root) = crate::defmacro_library::default_library_root() else {
        return Vec::new();
    };
    let (_, library) = cached_defmacro_library(&root);
    library
        .packages()
        .values()
        .map(|package| MacroLibrarySidebarEntry {
            name: package.name.clone(),
            params: package.params.clone(),
            outputs: package.outputs.clone(),
            summary: package.manifest.summary.clone(),
            tags: package.manifest.tags.clone(),
            imports: package.imports.clone(),
        })
        .collect()
}

pub(super) fn cached_defmacro_library(root: &Path) -> (u64, std::sync::Arc<DefmacroLibrary>) {
    DEFMACRO_LIBRARY_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let now = std::time::Instant::now();
        let root_mtime = file_mtime(root);
        if let Some(entry) = cache.get(root)
            && entry.root_mtime == root_mtime
            && now.duration_since(entry.checked_at) < DEFMACRO_LIBRARY_RECHECK_INTERVAL
        {
            return (entry.fingerprint, std::sync::Arc::clone(&entry.library));
        }
        let fingerprint = defmacro_library_fingerprint(root);
        if let Some(entry) = cache.get_mut(root)
            && entry.fingerprint == fingerprint
        {
            entry.root_mtime = root_mtime;
            entry.checked_at = now;
            return (fingerprint, std::sync::Arc::clone(&entry.library));
        }
        let library = match crate::defmacro_library::DefmacroLibrary::load_available(root) {
            Ok((library, errors)) => {
                for error in errors {
                    eprintln!(
                        "failed to load defmacro library package from '{}': {error}",
                        root.display()
                    );
                }
                library
            }
            Err(error) => {
                eprintln!(
                    "failed to load defmacro library '{}': {error}",
                    root.display()
                );
                DefmacroLibrary::empty(root)
            }
        };
        let library = std::sync::Arc::new(library);
        cache.insert(
            root.to_path_buf(),
            LibraryCacheEntry {
                fingerprint,
                root_mtime,
                checked_at: now,
                library: std::sync::Arc::clone(&library),
            },
        );
        (fingerprint, library)
    })
}

fn defmacro_library_for_props(props: &HashMap<String, Value>) -> Option<std::sync::Arc<DefmacroLibrary>> {
    let root = defmacro_library_root_for_props(props)?;
    Some(cached_defmacro_library(&root).1)
}

fn parse_patch_source_for_props(
    source: &str,
    intent: PatcherIntent,
    props: &HashMap<String, Value>,
) -> Result<Patch, String> {
    if let Some(library) = defmacro_library_for_props(props) {
        parse_patch_source_with_library(source, intent, &library)
    } else {
        parse_patch_source(source, intent)
    }
}

fn interaction_state_for_only_view(
    state: &state::PatcherInteractionState,
    view_key: &str,
) -> state::PatcherInteractionState {
    let mut filtered = state.clone();
    filtered
        .edit_state
        .nodes
        .retain(|_, edit| edit.view_key == view_key);
    filtered
        .edit_state
        .deleted_nodes
        .retain(|key| key.starts_with(&format!("{view_key}::")));
    filtered
        .edit_state
        .connections
        .retain(|_, edit| edit.view_key == view_key);
    filtered
        .edit_state
        .deleted_connections
        .retain(|key| key.starts_with(&format!("{view_key}::")));
    filtered
        .edit_state
        .input_presentations
        .retain(|_, edit| edit.view_key == view_key);
    filtered.edit_state.created_macros.clear();
    filtered.text_edit = filtered
        .text_edit
        .take()
        .filter(|_| active_patcher_view_key(state) == view_key);
    filtered.active_macro = view_key.strip_prefix("macro:").map(str::to_string);
    filtered
}

fn interaction_state_without_library_macro_views(
    state: &state::PatcherInteractionState,
    root_patch: &Patch,
) -> state::PatcherInteractionState {
    let library_views = root_patch
        .macros
        .iter()
        .filter(|macro_patch| is_unforked_library_macro(macro_patch, state))
        .map(|macro_patch| format!("macro:{}", macro_patch.name))
        .collect::<std::collections::HashSet<_>>();
    if library_views.is_empty() {
        return state.clone();
    }
    let mut filtered = state.clone();
    filtered
        .edit_state
        .nodes
        .retain(|_, edit| !library_views.contains(&edit.view_key));
    filtered.edit_state.deleted_nodes.retain(|key| {
        !key.split_once("::")
            .is_some_and(|(view, _)| library_views.contains(view))
    });
    filtered
        .edit_state
        .connections
        .retain(|_, edit| !library_views.contains(&edit.view_key));
    filtered.edit_state.deleted_connections.retain(|key| {
        !key.split_once("::")
            .is_some_and(|(view, _)| library_views.contains(view))
    });
    filtered
        .edit_state
        .input_presentations
        .retain(|_, edit| !library_views.contains(&edit.view_key));
    if library_views.contains(&active_patcher_view_key(state)) {
        filtered.active_macro = None;
        filtered.text_edit = None;
    }
    filtered
}

fn clear_persisted_macro_view_edits(
    state: &mut state::PatcherInteractionState,
    macro_names: &[String],
) {
    if macro_names.is_empty() {
        return;
    }
    let views = macro_names
        .iter()
        .map(|name| format!("macro:{name}"))
        .collect::<std::collections::HashSet<_>>();
    state
        .edit_state
        .nodes
        .retain(|_, edit| !views.contains(&edit.view_key));
    state.edit_state.deleted_nodes.retain(|key| {
        !key.split_once("::")
            .is_some_and(|(view, _)| views.contains(view))
    });
    state
        .edit_state
        .connections
        .retain(|_, edit| !views.contains(&edit.view_key));
    state.edit_state.deleted_connections.retain(|key| {
        !key.split_once("::")
            .is_some_and(|(view, _)| views.contains(view))
    });
    state
        .edit_state
        .input_presentations
        .retain(|_, edit| !views.contains(&edit.view_key));
    for view in &views {
        state.z_order.remove(view);
    }
    if views.contains(&active_patcher_view_key(state)) {
        state.selected_nodes.clear();
        state.selected_cable = None;
        state.hovered_node = None;
        state.hovered_input_port = None;
        state.hovered_output_port = None;
        state.hovered_label_arg = None;
        state.text_edit = None;
        state.drag = None;
    }
}

fn public_macro_library_action_kind(
    kind: state::PatcherMacroLibraryActionKind,
) -> MacroLibraryActionKind {
    match kind {
        state::PatcherMacroLibraryActionKind::SaveToLibrary => {
            MacroLibraryActionKind::SaveToLibrary
        }
        state::PatcherMacroLibraryActionKind::Fork => MacroLibraryActionKind::Fork,
    }
}

fn state_macro_library_action_kind(
    kind: MacroLibraryActionKind,
) -> state::PatcherMacroLibraryActionKind {
    match kind {
        MacroLibraryActionKind::SaveToLibrary => {
            state::PatcherMacroLibraryActionKind::SaveToLibrary
        }
        MacroLibraryActionKind::Fork => state::PatcherMacroLibraryActionKind::Fork,
    }
}

/// Which macro-library action the editor's button offers for the macro view
/// open on `path` — save-to-library for a macro the patch defines itself, fork
/// for one it takes from the library.
///
/// This resolves the origin by *name* instead of projecting the patch. The
/// projection path answers the same question: a top-level `(defmacro name …)`
/// always projects as [`MacroOrigin::Local`] and shadows a same-named package
/// (see `lisp::parse_patch_source_with_library`), and every other package is
/// appended as [`MacroOrigin::Library`]. Going through the projector to learn
/// that meant re-reading the library from disk and laying out every library
/// macro on every editor tick, which is pure waste for a two-string answer.
pub fn active_macro_library_action_for_path(
    path: impl AsRef<Path>,
    source: &str,
    _intent: PatcherIntent,
) -> Result<Option<ActiveMacroLibraryAction>, String> {
    let Some(active_macro) = active_macro_name_for_path(path.as_ref()) else {
        return Ok(None);
    };
    let action = macro_library_action_kind_for_name(source, &active_macro)?;
    Ok(action.map(|kind| ActiveMacroLibraryAction {
        macro_name: active_macro,
        kind: public_macro_library_action_kind(kind),
    }))
}

pub fn apply_active_macro_library_action_for_path(
    path: impl AsRef<Path>,
    source: &str,
    layout: Option<&str>,
    intent: PatcherIntent,
) -> Result<MacroLibraryActionResult, String> {
    let path = path.as_ref();
    let action = active_macro_library_action_for_path(path, source, intent)?
        .ok_or_else(|| "No active macro is selected in the patch editor".to_string())?;
    let library = default_defmacro_library_for_write()?;
    let state = active_interaction_state_for_path(path, &action.macro_name).unwrap_or_default();
    apply_macro_library_action_for_emitted_source(
        path, source, layout, intent, &library, &action, &state,
    )
}

/// Run a macro-library action against the patcher's *emitted* revision.
///
/// `source` is what the patcher handed the editor as its last valid revision:
/// a full regeneration of the model with every pending interaction edit
/// already baked in (see `patcher_writeback_payload`). Replaying the edit
/// writeback on top of it would apply the same created nodes, connections and
/// macro instances a second time and duplicate that whole subgraph in the root
/// patch, so the action reprojects the emitted source with an edit-free state
/// and only carries the layout forward.
fn apply_macro_library_action_for_emitted_source(
    path: &Path,
    source: &str,
    layout: Option<&str>,
    intent: PatcherIntent,
    library: &DefmacroLibrary,
    action: &ActiveMacroLibraryAction,
    state: &state::PatcherInteractionState,
) -> Result<MacroLibraryActionResult, String> {
    // Prefer the layout's graph payload over parsing the emitted source: the
    // payload is the model the patcher actually holds, while a reparse loses
    // every distinction the generated lisp cannot express (spec §4.1b) — most
    // visibly, each inline literal comes back as a standalone constant node
    // with no saved position, so the patch appears to re-lay-itself-out the
    // moment a macro is saved to the library.
    let mut root_patch = match layout.and_then(sidecar::patch_from_layout_json) {
        Some(mut patch) => {
            lisp::resolve_library_macros(&mut patch, library, intent);
            lisp::resolve_node_operators(&mut patch);
            patch
        }
        None => {
            let mut patch = parse_patch_source_with_library(source, intent, library)?;
            if let Some(layout) = layout {
                sidecar::apply_layout_json(layout, "active patcher layout", &mut patch)?;
            }
            patch
        }
    };
    let props = HashMap::from([
        (
            "path".to_string(),
            Value::String(path.to_string_lossy().into_owned()),
        ),
        (
            "intent".to_string(),
            Value::Keyword(match intent {
                PatcherIntent::Effect => "effect".to_string(),
                PatcherIntent::Instrument => "instrument".to_string(),
            }),
        ),
        (
            "defmacro-library-root".to_string(),
            Value::String(library.root().to_string_lossy().into_owned()),
        ),
    ]);
    // Edit-free: the pending edits are already part of `source`. Only the
    // active macro view survives, so layout reprojection still scopes to it.
    let projection_state = state::PatcherInteractionState {
        active_macro: state.active_macro.clone(),
        ..state::PatcherInteractionState::default()
    };
    let generated_node_ids = std::collections::HashMap::new();
    let emitted_layout = match layout {
        Some(layout) => layout.to_string(),
        None => {
            let emitted_layout = writeback_layout_for_source(
                source,
                intent,
                &props,
                &root_patch,
                &projection_state,
                &generated_node_ids,
            )?;
            sidecar::apply_layout_json(
                &emitted_layout,
                "active patcher emitted layout",
                &mut root_patch,
            )?;
            emitted_layout
        }
    };
    let state_action = state::PatcherMacroLibraryAction {
        kind: state_macro_library_action_kind(action.kind),
        macro_name: action.macro_name.clone(),
    };
    let (source, layout) = apply_macro_library_action(
        source.to_string(),
        emitted_layout,
        &state_action,
        &root_patch,
        intent,
        &props,
        library,
        &projection_state,
        &generated_node_ids,
    )?;
    Ok(MacroLibraryActionResult {
        macro_name: action.macro_name.clone(),
        kind: action.kind,
        source,
        layout,
    })
}

pub fn flush_staged_library_macro_edits_for_path(
    path: impl AsRef<Path>,
    source: &str,
    layout: Option<&str>,
    intent: PatcherIntent,
) -> Result<Vec<String>, String> {
    let path = path.as_ref();
    let Some((state_key, state)) = interaction_state_for_path(path) else {
        return Ok(Vec::new());
    };
    let library = default_defmacro_library_for_write()?;
    let mut root_patch = parse_patch_source_with_library(source, intent, &library)?;
    if let Some(layout) = layout {
        sidecar::apply_layout_json(layout, "active patcher layout", &mut root_patch)?;
    }
    let persisted = persist_library_macro_edits(&root_patch, intent, &state, &library)?;
    if persisted.is_empty() {
        return Ok(persisted);
    }
    let keys = state::patcher_keys_for_path(path);
    for key in &keys {
        let mut state = state::get_patcher_interaction_state(*key);
        clear_persisted_macro_view_edits(&mut state, &persisted);
        state::set_patcher_interaction_state(*key, state);
    }
    if !keys.contains(&state_key) {
        let mut state = state;
        clear_persisted_macro_view_edits(&mut state, &persisted);
        state::set_patcher_interaction_state(state_key, state);
    }
    Ok(persisted)
}

fn active_macro_name_for_path(path: &Path) -> Option<String> {
    state::patcher_keys_for_path(path)
        .into_iter()
        .rev()
        .find_map(|key| {
            state::get_patcher_interaction_state(key)
                .active_macro
                .filter(|name| !name.trim().is_empty())
        })
}

fn interaction_state_for_path(path: &Path) -> Option<(u64, state::PatcherInteractionState)> {
    state::patcher_keys_for_path(path)
        .into_iter()
        .rev()
        .map(|key| (key, state::get_patcher_interaction_state(key)))
        .enumerate()
        .max_by_key(|(idx, (_, state))| (interaction_edit_score(state), *idx))
        .map(|(_, entry)| entry)
}

fn interaction_edit_score(state: &state::PatcherInteractionState) -> usize {
    state.edit_state.nodes.len()
        + state.edit_state.connections.len()
        + state.edit_state.input_presentations.len()
        + state.edit_state.deleted_nodes.len()
        + state.edit_state.deleted_connections.len()
        + state.edit_state.created_macros.len()
        + usize::from(state.text_edit.is_some())
}

fn active_interaction_state_for_path(
    path: &Path,
    macro_name: &str,
) -> Option<state::PatcherInteractionState> {
    let view_key = format!("macro:{macro_name}");
    state::patcher_keys_for_path(path)
        .into_iter()
        .map(state::get_patcher_interaction_state)
        .filter(|state| state.active_macro.as_deref() == Some(macro_name))
        .enumerate()
        .max_by_key(|(idx, state)| (macro_view_edit_score(state, &view_key), *idx))
        .map(|(_, state)| state)
}

fn macro_view_edit_score(state: &state::PatcherInteractionState, view_key: &str) -> usize {
    let key_prefix = format!("{view_key}::");
    state
        .edit_state
        .nodes
        .values()
        .filter(|edit| edit.view_key == view_key)
        .count()
        + state
            .edit_state
            .connections
            .values()
            .filter(|edit| edit.view_key == view_key)
            .count()
        + state
            .edit_state
            .input_presentations
            .values()
            .filter(|edit| edit.view_key == view_key)
            .count()
        + state
            .edit_state
            .deleted_nodes
            .iter()
            .filter(|key| key.starts_with(&key_prefix))
            .count()
        + state
            .edit_state
            .deleted_connections
            .iter()
            .filter(|key| key.starts_with(&key_prefix))
            .count()
        + usize::from(
            state
                .text_edit
                .as_ref()
                .is_some_and(|_| active_patcher_view_key(state) == view_key),
        )
}

fn library_macro_view_has_edits(state: &state::PatcherInteractionState, view_key: &str) -> bool {
    let scoped_prefix = format!("{view_key}::");
    state
        .edit_state
        .nodes
        .values()
        .any(|edit| edit.view_key == view_key)
        || state
            .edit_state
            .connections
            .values()
            .any(|edit| edit.view_key == view_key)
        || state
            .edit_state
            .deleted_nodes
            .iter()
            .any(|key| key.starts_with(&scoped_prefix))
        || state
            .edit_state
            .deleted_connections
            .iter()
            .any(|key| key.starts_with(&scoped_prefix))
        || state
            .edit_state
            .input_presentations
            .values()
            .any(|edit| edit.view_key == view_key)
}

/// Origin of `macro_name` as a macro-library action, resolved from names
/// alone: no library parse, no projection, no layout — just the source's
/// top-level defmacro names and the (mtime-cached) library package index.
///
/// This replaces a lookup through a fully projected `Patch` whose
/// `MacroPatch::origin` encodes exactly the same rule.
fn macro_library_action_kind_for_name(
    source: &str,
    macro_name: &str,
) -> Result<Option<state::PatcherMacroLibraryActionKind>, String> {
    let library = crate::defmacro_library::default_library_root()
        .map(|root| cached_defmacro_library(&root).1);
    macro_library_action_kind_in(source, macro_name, library.as_deref())
}

fn macro_library_action_kind_in(
    source: &str,
    macro_name: &str,
    library: Option<&DefmacroLibrary>,
) -> Result<Option<state::PatcherMacroLibraryActionKind>, String> {
    if lisp::local_defmacro_names(source)?
        .iter()
        .any(|name| name == macro_name)
    {
        return Ok(Some(state::PatcherMacroLibraryActionKind::SaveToLibrary));
    }
    Ok(library
        .and_then(|library| library.package(macro_name))
        .map(|_| state::PatcherMacroLibraryActionKind::Fork))
}

fn default_defmacro_library_for_write() -> Result<DefmacroLibrary, String> {
    let root = crate::defmacro_library::default_library_root()
        .ok_or_else(|| "defmacro library root was not found".to_string())?;
    let (library, errors) =
        DefmacroLibrary::load_available(&root).map_err(|error| error.to_string())?;
    for error in errors {
        eprintln!(
            "failed to load defmacro library package from '{}': {error}",
            root.display()
        );
    }
    Ok(library)
}

fn staged_library_macro_writeback(
    macro_patch: &MacroPatch,
    intent: PatcherIntent,
    state: &state::PatcherInteractionState,
    library: &crate::defmacro_library::DefmacroLibrary,
) -> Result<writeback::PatchWritebackResult, String> {
    let MacroOrigin::Library { source_path, .. } = &macro_patch.origin else {
        return Err(format!(
            "cannot stage `{}`: macro is not from the library",
            macro_patch.name
        ));
    };
    let source_path = PathBuf::from(source_path);
    let source = std::fs::read_to_string(&source_path)
        .map_err(|error| format!("failed to read '{}': {error}", source_path.display()))?;
    let view_key = format!("macro:{}", macro_patch.name);
    let library_state = interaction_state_for_only_view(state, &view_key);
    writeback::emit_patch_writeback_result_with_library(&source, intent, &library_state, library)
        .map_err(|error| format!("{error:?}"))
}

/// The library macro `fork-macro` acts on: the single selected node's when
/// it is an instance of one, else the macro whose view is open.
fn forkable_library_macro(
    root_patch: &Patch,
    state: &state::PatcherInteractionState,
    view_key: &str,
) -> Option<String> {
    let is_forkable = |name: &str| {
        root_patch
            .macros
            .iter()
            .any(|macro_patch| macro_patch.name == name && is_unforked_library_macro(macro_patch, state))
    };
    let selected = (state.selected_nodes.len() == 1)
        .then(|| state.selected_nodes.iter().next())
        .flatten()
        .and_then(|node_id| {
            let patch = active_patcher_patch(root_patch, state);
            let patch = patch_with_interaction_state(patch, state, view_key);
            patch
                .nodes
                .iter()
                .find(|candidate| &candidate.id == node_id && candidate.kind == NodeKind::MacroInstance)
                .map(|instance| instance.op.clone())
        });
    selected
        .filter(|name| is_forkable(name))
        .or_else(|| state.active_macro.clone().filter(|name| is_forkable(name)))
}

/// Names of the library macros the patch still takes from the package: the
/// ones whose instances wear the library badge.
fn unforked_library_macro_names(
    root_patch: &Patch,
    state: &state::PatcherInteractionState,
) -> HashSet<String> {
    root_patch
        .macros
        .iter()
        .filter(|macro_patch| is_unforked_library_macro(macro_patch, state))
        .map(|macro_patch| macro_patch.name.clone())
        .collect()
}

/// A library macro the patch still takes from the package: not forked into a
/// local copy (`PatchEditState::forked_macros`).
fn is_unforked_library_macro(macro_patch: &MacroPatch, state: &state::PatcherInteractionState) -> bool {
    matches!(macro_patch.origin, MacroOrigin::Library { .. })
        && !state.edit_state.forked_macros.contains(&macro_patch.name)
}

/// Names of the macros the edited patch calls: from the root and every local
/// defmacro (all of which are emitted), then through each called macro's body.
/// A library macro whose last instance was deleted is not among them, so its
/// view's pending edits are neither compiled nor written to the package.
fn macros_called_by_edited_patch(
    root_patch: &Patch,
    state: &state::PatcherInteractionState,
) -> HashSet<String> {
    let visible = sidecar::root_patch_with_interaction(root_patch, state);
    let bodies = visible
        .macros
        .iter()
        .map(|macro_patch| (macro_patch.name.as_str(), &macro_patch.patch))
        .collect::<HashMap<_, _>>();
    let mut pending = std::iter::once(&visible)
        .chain(
            visible
                .macros
                .iter()
                .filter(|macro_patch| matches!(macro_patch.origin, MacroOrigin::Local))
                .map(|macro_patch| &macro_patch.patch),
        )
        .collect::<Vec<_>>();
    let mut called = HashSet::new();
    while let Some(scope) = pending.pop() {
        for node in &scope.nodes {
            if node.kind == NodeKind::MacroInstance && called.insert(node.op.clone())
                && let Some(body) = bodies.get(node.op.as_str())
            {
                pending.push(body);
            }
        }
    }
    called
}

/// The unforked library macros the edited patch still calls whose views
/// have pending edits.
fn library_macros_with_live_edits<'a>(
    root_patch: &'a Patch,
    state: &state::PatcherInteractionState,
) -> Vec<&'a MacroPatch> {
    let edited = root_patch
        .macros
        .iter()
        .filter(|macro_patch| is_unforked_library_macro(macro_patch, state))
        .filter(|macro_patch| {
            library_macro_view_has_edits(state, &format!("macro:{}", macro_patch.name))
        })
        .collect::<Vec<_>>();
    if edited.is_empty() {
        return edited;
    }
    let called = macros_called_by_edited_patch(root_patch, state);
    edited
        .into_iter()
        .filter(|macro_patch| called.contains(&macro_patch.name))
        .collect()
}

fn library_with_staged_macro_edits(
    root_patch: &Patch,
    intent: PatcherIntent,
    state: &state::PatcherInteractionState,
    library: &crate::defmacro_library::DefmacroLibrary,
) -> Result<crate::defmacro_library::DefmacroLibrary, String> {
    let mut staged_library = library.clone();
    for macro_patch in library_macros_with_live_edits(root_patch, state) {
        let emitted = staged_library_macro_writeback(macro_patch, intent, state, &staged_library)?;
        staged_library = staged_library
            .with_package_source(&macro_patch.name, &emitted.source)
            .map_err(|error| error.to_string())?;
    }
    Ok(staged_library)
}

fn persist_library_macro_edits(
    root_patch: &Patch,
    intent: PatcherIntent,
    state: &state::PatcherInteractionState,
    library: &crate::defmacro_library::DefmacroLibrary,
) -> Result<Vec<String>, String> {
    let mut persisted = Vec::new();
    for macro_patch in library_macros_with_live_edits(root_patch, state) {
        let MacroOrigin::Library {
            source_path,
            layout_path,
        } = &macro_patch.origin
        else {
            continue;
        };
        let view_key = format!("macro:{}", macro_patch.name);
        let source_path = PathBuf::from(source_path);
        let source = std::fs::read_to_string(&source_path)
            .map_err(|error| format!("failed to read '{}': {error}", source_path.display()))?;
        let library_state = interaction_state_for_only_view(state, &view_key);
        let mut previous_patch = parse_patch_source_for_props_like_library_source(
            &source,
            intent,
            library,
            &macro_patch.name,
        )?;
        sidecar::apply_layout_file(&PathBuf::from(layout_path), &mut previous_patch)?;
        let emitted = writeback::emit_patch_writeback_result_with_library(
            &source,
            intent,
            &library_state,
            library,
        )
        .map_err(|error| format!("{error:?}"))?;
        let package_dir = source_path.parent().ok_or_else(|| {
            format!(
                "failed to resolve package directory for '{}'",
                source_path.display()
            )
        })?;
        let package = DefmacroPackage::from_source(package_dir, &macro_patch.name, &emitted.source)
            .map_err(|error| error.to_string())?;
        let mut emitted_patch = parse_patch_source_for_props_like_library_source(
            &emitted.source,
            intent,
            library,
            &macro_patch.name,
        )?;
        let layout = sidecar::emitted_layout_json_with_node_map(
            &mut emitted_patch,
            &previous_patch,
            &library_state,
            &emitted.generated_node_ids,
        )?;
        write_atomic_text(&source_path, &emitted.source)?;
        write_atomic_text(&PathBuf::from(layout_path), &layout)?;
        let manifest_json = serde_json::to_string_pretty(&package.rebuilt_manifest())
            .map(|json| format!("{json}\n"))
            .map_err(|error| {
                format!(
                    "failed to serialize `{}` manifest: {error}",
                    macro_patch.name
                )
            })?;
        write_atomic_text(&package.manifest_path, &manifest_json)?;
        persisted.push(macro_patch.name.clone());
    }
    if !persisted.is_empty() {
        invalidate_defmacro_library_cache();
    }
    Ok(persisted)
}

fn parse_patch_source_for_props_like_library_source(
    source: &str,
    intent: PatcherIntent,
    library: &crate::defmacro_library::DefmacroLibrary,
    macro_name: &str,
) -> Result<Patch, String> {
    let mut patch = parse_patch_source_with_library(source, intent, library)?;
    patch
        .macros
        .retain(|macro_patch| macro_patch.name == macro_name);
    Ok(patch)
}

fn write_atomic_text(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create '{}': {error}", parent.display()))?;
    }
    let tmp_path = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("patcher-write"),
        std::process::id()
    ));
    std::fs::write(&tmp_path, contents)
        .map_err(|error| format!("failed to write '{}': {error}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("failed to replace '{}': {error}", path.display())
    })
}

fn writeback_layout_for_source(
    source: &str,
    intent: PatcherIntent,
    props: &HashMap<String, Value>,
    previous_root_patch: &Patch,
    interaction_state: &state::PatcherInteractionState,
    generated_node_ids: &std::collections::HashMap<(String, String), String>,
) -> Result<String, String> {
    let mut emitted_patch = parse_patch_source_for_props(source, intent, props)?;
    sidecar::emitted_layout_json_with_node_map(
        &mut emitted_patch,
        previous_root_patch,
        interaction_state,
        generated_node_ids,
    )
}

fn apply_macro_library_action(
    source: String,
    layout: String,
    action: &state::PatcherMacroLibraryAction,
    root_patch: &Patch,
    intent: PatcherIntent,
    props: &HashMap<String, Value>,
    library: &DefmacroLibrary,
    interaction_state: &state::PatcherInteractionState,
    generated_node_ids: &std::collections::HashMap<(String, String), String>,
) -> Result<(String, String), String> {
    match action.kind {
        state::PatcherMacroLibraryActionKind::SaveToLibrary => save_local_macro_to_library(
            source,
            layout,
            &action.macro_name,
            root_patch,
            intent,
            props,
            library,
            interaction_state,
            generated_node_ids,
        ),
        state::PatcherMacroLibraryActionKind::Fork => fork_library_macro_to_local(
            source,
            &action.macro_name,
            root_patch,
            intent,
            props,
            library,
            interaction_state,
            generated_node_ids,
        ),
    }
}

/// Prefix `macro_source` with a `(use-defmacro …)` line for every library
/// package it calls, so a saved package carries its own dependencies. Already
/// present imports are kept as-is and the macro's own name is never imported.
fn with_library_imports(macro_source: &str, macro_name: &str, library: &DefmacroLibrary) -> String {
    let Ok(tokens) = Parser::new(macro_source.to_string()).parse() else {
        return macro_source.to_string();
    };
    let Ok(exprs) = ASTParser::new(tokens).parse() else {
        return macro_source.to_string();
    };
    let mut declared = exprs
        .iter()
        .filter_map(|expr| match expr {
            Expression::List(items) if lisp::symbol_at(items, 0) == Some("use-defmacro") => {
                lisp::symbol_at(items, 1).map(str::to_string)
            }
            _ => None,
        })
        .collect::<HashSet<_>>();
    declared.insert(macro_name.to_string());

    let mut missing = std::collections::BTreeSet::new();
    let mut stack = exprs.iter().collect::<Vec<_>>();
    while let Some(expr) = stack.pop() {
        let (Expression::List(items) | Expression::QuoteList(items)) = expr else {
            continue;
        };
        if let Some(op) = lisp::symbol_at(items, 0)
            && !declared.contains(op)
            && library.packages().contains_key(op)
        {
            missing.insert(op.to_string());
        }
        stack.extend(items.iter());
    }
    if missing.is_empty() {
        return macro_source.to_string();
    }
    let imports = missing
        .iter()
        .map(|name| format!("(use-defmacro {name})"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{imports}\n{macro_source}")
}

fn save_local_macro_to_library(
    source: String,
    layout: String,
    macro_name: &str,
    root_patch: &Patch,
    intent: PatcherIntent,
    props: &HashMap<String, Value>,
    library: &DefmacroLibrary,
    interaction_state: &state::PatcherInteractionState,
    generated_node_ids: &std::collections::HashMap<(String, String), String>,
) -> Result<(String, String), String> {
    eprintln!(
        "[patcher macro-library-action save start] macro={macro_name} library_root={} source_len={} layout_len={}",
        library.root().display(),
        source.len(),
        layout.len()
    );
    let Some(macro_patch) = root_patch
        .macros
        .iter()
        .find(|macro_patch| macro_patch.name == macro_name)
    else {
        return Err(format!(
            "cannot save `{macro_name}`: local macro was not found"
        ));
    };
    if !matches!(macro_patch.origin, MacroOrigin::Local) {
        return Err(format!(
            "cannot save `{macro_name}`: macro is already from the library"
        ));
    }
    let package_dir = library.root().join(macro_name);
    if package_dir.exists() {
        eprintln!(
            "[patcher macro-library-action save blocked] macro={macro_name} package_dir={} reason=exists",
            package_dir.display()
        );
        return Err(format!(
            "cannot save `{macro_name}`: library package already exists"
        ));
    }
    let macro_source = writeback::extract_macro_source(&source, macro_name)
        .map_err(|error| format!("{error:?}"))?;
    // The extracted form is the `defmacro` alone. Any library macro it calls
    // must be re-declared as the package's own `use-defmacro` dependency, or
    // materializing the package into another patch resolves the call against
    // nothing and the compiler reports "Unknown operator".
    let macro_source = with_library_imports(&macro_source, macro_name, library);
    let package = DefmacroPackage::from_source(&package_dir, macro_name, &macro_source)
        .map_err(|error| error.to_string())?;
    let package_layout = layout_json_for_single_macro_scope(&layout, macro_name)?;
    let manifest_json = serde_json::to_string_pretty(&package.rebuilt_manifest())
        .map(|json| format!("{json}\n"))
        .map_err(|error| format!("failed to serialize `{macro_name}` manifest: {error}"))?;

    write_atomic_text(&package.source_path, &format!("{macro_source}\n"))?;
    eprintln!(
        "[patcher macro-library-action save wrote-source] macro={macro_name} path={}",
        package.source_path.display()
    );
    write_atomic_text(&package.layout_path, &package_layout)?;
    eprintln!(
        "[patcher macro-library-action save wrote-layout] macro={macro_name} path={}",
        package.layout_path.display()
    );
    write_atomic_text(&package.manifest_path, &manifest_json)?;
    invalidate_defmacro_library_cache();
    eprintln!(
        "[patcher macro-library-action save wrote-manifest] macro={macro_name} path={}",
        package.manifest_path.display()
    );

    let imported_source = writeback::replace_macro_with_import(&source, macro_name)
        .map_err(|error| format!("{error:?}"))?;
    let root_state = interaction_state_without_library_macro_views(interaction_state, root_patch);
    let final_layout = writeback_layout_for_source(
        &imported_source,
        intent,
        props,
        root_patch,
        &root_state,
        generated_node_ids,
    )
    .and_then(|layout| remove_macro_scope_from_layout_json(&layout, macro_name))?;
    eprintln!(
        "[patcher macro-library-action save success] macro={macro_name} package_dir={}",
        package_dir.display()
    );
    Ok((imported_source, final_layout))
}

fn fork_library_macro_to_local(
    source: String,
    macro_name: &str,
    root_patch: &Patch,
    intent: PatcherIntent,
    props: &HashMap<String, Value>,
    library: &DefmacroLibrary,
    interaction_state: &state::PatcherInteractionState,
    generated_node_ids: &std::collections::HashMap<(String, String), String>,
) -> Result<(String, String), String> {
    eprintln!(
        "[patcher macro-library-action fork start] macro={macro_name} library_root={} source_len={}",
        library.root().display(),
        source.len()
    );
    let Some(macro_patch) = root_patch
        .macros
        .iter()
        .find(|macro_patch| macro_patch.name == macro_name)
    else {
        return Err(format!(
            "cannot fork `{macro_name}`: library macro was not found"
        ));
    };
    if !matches!(macro_patch.origin, MacroOrigin::Library { .. }) {
        return Err(format!(
            "cannot fork `{macro_name}`: macro is already local"
        ));
    }
    let Some(package) = library.package(macro_name) else {
        return Err(format!(
            "cannot fork `{macro_name}`: library package was not found"
        ));
    };
    let forked_source = writeback::replace_import_with_macro(&source, macro_name, &package.source)
        .map_err(|error| format!("{error:?}"))?;
    let final_layout = writeback_layout_for_source(
        &forked_source,
        intent,
        props,
        root_patch,
        interaction_state,
        generated_node_ids,
    )
    .and_then(|layout| merge_package_macro_layout(&layout, &package.layout_path, macro_name))?;
    eprintln!(
        "[patcher macro-library-action fork success] macro={macro_name} source_path={} layout_path={}",
        package.source_path.display(),
        package.layout_path.display()
    );
    Ok((forked_source, final_layout))
}

fn layout_json_for_single_macro_scope(layout: &str, macro_name: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(layout)
        .map_err(|error| format!("failed to parse emitted layout json: {error}"))?;
    let scope = value
        .get("macros")
        .and_then(|macros| macros.get(macro_name))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    serde_json::to_string_pretty(&serde_json::json!({
        "version": 1,
        "root": {},
        "macros": {
            macro_name: scope
        }
    }))
    .map(|json| format!("{json}\n"))
    .map_err(|error| format!("failed to serialize `{macro_name}` layout: {error}"))
}

fn remove_macro_scope_from_layout_json(layout: &str, macro_name: &str) -> Result<String, String> {
    let mut value: serde_json::Value = serde_json::from_str(layout)
        .map_err(|error| format!("failed to parse emitted layout json: {error}"))?;
    if let Some(macros) = value
        .get_mut("macros")
        .and_then(|macros| macros.as_object_mut())
    {
        macros.remove(macro_name);
    }
    // The graph payload must drop the local definition too, or reloading finds
    // a `Local` macro whose `defmacro` is no longer in the source and the
    // generator re-emits it — silently undoing the save. Removing it lets
    // `resolve_library_macros` reattach the freshly written package with the
    // right `Library` origin on the next load.
    if let Some(macros) = value
        .get_mut("graph")
        .and_then(|graph| graph.get_mut("macros"))
        .and_then(|macros| macros.as_array_mut())
    {
        macros.retain(|entry| entry.get("name").and_then(|name| name.as_str()) != Some(macro_name));
    }
    serde_json::to_string_pretty(&value)
        .map(|json| format!("{json}\n"))
        .map_err(|error| format!("failed to serialize root layout: {error}"))
}

fn merge_package_macro_layout(
    layout: &str,
    package_layout_path: &Path,
    macro_name: &str,
) -> Result<String, String> {
    if !package_layout_path.exists() {
        return Ok(layout.to_string());
    }
    let package_layout = std::fs::read_to_string(package_layout_path).map_err(|error| {
        format!(
            "failed to read library macro layout '{}': {error}",
            package_layout_path.display()
        )
    })?;
    let package_value: serde_json::Value =
        serde_json::from_str(&package_layout).map_err(|error| {
            format!(
                "failed to parse library macro layout '{}': {error}",
                package_layout_path.display()
            )
        })?;
    let Some(scope) = package_value
        .get("macros")
        .and_then(|macros| macros.get(macro_name))
        .cloned()
    else {
        return Ok(layout.to_string());
    };
    let mut value: serde_json::Value = serde_json::from_str(layout)
        .map_err(|error| format!("failed to parse emitted layout json: {error}"))?;
    if value
        .get("macros")
        .and_then(|macros| macros.as_object())
        .is_none()
    {
        value["macros"] = serde_json::json!({});
    }
    let Some(macros) = value
        .get_mut("macros")
        .and_then(|macros| macros.as_object_mut())
    else {
        return Err("emitted layout macros field is not an object".to_string());
    };
    macros.insert(macro_name.to_string(), scope);
    serde_json::to_string_pretty(&value)
        .map(|json| format!("{json}\n"))
        .map_err(|error| format!("failed to serialize forked layout: {error}"))
}

fn patcher_writeback_payload(node: &LayoutNode) -> Value {
    let path = prop_str(&node.props, "path").or_else(|| prop_str(&node.props, "file"))
        .unwrap_or_default();
    match PatcherPreviewRequest::capture(node).and_then(PatcherPreviewRequest::prepare) {
        Ok(prepared) => map_value(vec![
            ("status", Value::Keyword("valid".to_string())),
            ("path", Value::String(path)),
            ("source", Value::String(prepared.source)),
            ("compile-source", Value::String(prepared.compile_source)),
            ("layout", Value::String(prepared.layout)),
        ]),
        Err(error) => {
            debug_log_writeback_event("payload-invalid", &error);
            map_value(vec![
                ("status", Value::Keyword("invalid".to_string())),
                ("path", Value::String(path)),
                ("diagnostic", Value::String(error)),
            ])
        }
    }
}

pub(super) fn patcher_intent_from_props(props: &HashMap<String, Value>) -> PatcherIntent {
    match props.get("intent") {
        Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "effect" => {
            PatcherIntent::Effect
        }
        _ => PatcherIntent::Instrument,
    }
}

fn map_value(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
            .collect(),
    )
}

fn prop_keyword(node: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = node else {
        return None;
    };
    map.get(key).and_then(|value| match &*value.borrow() {
        Value::Keyword(value) | Value::String(value) => Some(value.clone()),
        _ => None,
    })
}

fn debug_patch_for_state(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
    view_key: &str,
) -> Option<Patch> {
    let (_, root_patch) = load_patch_from_props(&node.props).ok()?;
    let patch = active_patcher_patch(&root_patch, state);
    Some(patch_with_interaction_state(patch, state, view_key))
}

/// The macros and argument symbols an open text edit can complete to.
fn autocomplete_scope_for_state(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
    view_key: &str,
) -> (Vec<MacroPatch>, Vec<String>) {
    let patch = debug_patch_for_state(node, state, view_key);
    let symbols = match (patch.as_ref(), state.text_edit.as_ref()) {
        (Some(patch), Some(edit)) => text::autocomplete_symbols_for_patch(patch, &edit.node_id),
        _ => Vec::new(),
    };
    (autocomplete_macros_for_patch(&node.props, patch.as_ref()), symbols)
}

pub(super) fn autocomplete_macros_for_patch(
    props: &HashMap<String, Value>,
    patch: Option<&Patch>,
) -> Vec<MacroPatch> {
    let mut macros = patch.map(|patch| patch.macros.clone()).unwrap_or_default();
    if let Some(library) = defmacro_library_for_props(props) {
        let existing = macros
            .iter()
            .map(|macro_patch| macro_patch.name.clone())
            .collect::<std::collections::HashSet<_>>();
        for package in library.packages().values() {
            if existing.contains(&package.name) {
                continue;
            }
            macros.push(MacroPatch {
                name: package.name.clone(),
                params: package.params.clone(),
                outputs: package.outputs.clone(),
                patch: Patch::default(),
                origin: MacroOrigin::Library {
                    source_path: package.source_path.to_string_lossy().to_string(),
                    layout_path: package.layout_path.to_string_lossy().to_string(),
                },
            });
        }
    }
    macros
}

fn toggle_selected_cable_segmented(
    node: &LayoutNode,
    state: &mut state::PatcherInteractionState,
    view_key: &str,
) -> bool {
    let selected_cable = match state.selected_cable.clone() {
        Some(selected_cable) => selected_cable,
        None => return false,
    };
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let Some(connection) = patch
        .connections
        .iter()
        .find(|connection| state::source_connection_id(connection) == selected_cable)
    else {
        return false;
    };
    let segmented = connection.segment.is_some_and(|segment| segment.is_segmented);
    let pan_state = state::get_patcher_pan_state(patcher_state_key(node));
    set_cables_segmented(
        node.rect,
        &pan_state,
        state,
        view_key,
        &patch,
        std::slice::from_ref(&selected_cable),
        !segmented,
    );
    state.drag = None;
    true
}

/// Segment (`on`) or unsegment `cables`. A newly segmented cable runs
/// halfway between its ports, keeping a row it had before; a tied one gets a
/// run before its ties and one after, where the bundle puts them. Returns
/// whether any cable changed.
fn set_cables_segmented(
    rect: crate::layout::Rect,
    pan_state: &state::PatcherPanState,
    state: &mut state::PatcherInteractionState,
    view_key: &str,
    patch: &Patch,
    cables: &[String],
    on: bool,
) -> bool {
    // Lay the ties out with every cable switched, for the runs they would get.
    let mut toggled = patch.clone();
    let mut changed = Vec::new();
    for connection in &mut toggled.connections {
        let id = state::source_connection_id(connection);
        if !cables.contains(&id) {
            continue;
        }
        let current = connection.segment.unwrap_or(CableSegmentInfo {
            is_segmented: false,
            segment_row: 0.0,
            after_row: None,
        });
        if current.is_segmented == on {
            continue;
        }
        connection.segment = Some(CableSegmentInfo {
            is_segmented: on,
            ..current
        });
        changed.push(id);
    }
    if changed.is_empty() {
        return false;
    }
    let node_rects = geometry::patch_node_rects(patch, rect, pan_state);
    let zoom = geometry::patcher_zoom(pan_state);
    let (_, tie_layout) = ties::patch_tie_layout(
        &toggled,
        &node_rects,
        geometry::patcher_origin(rect, pan_state),
        zoom,
    );
    let input_indices = geometry::patch_input_indices(patch);
    let input_slot_counts = geometry::patch_input_slot_counts(patch, &input_indices);
    let output_counts = geometry::patch_output_counts(patch);
    for connection in &patch.connections {
        let id = state::source_connection_id(connection);
        if !changed.contains(&id) {
            continue;
        }
        let mut segment = toggled
            .connections
            .iter()
            .find(|toggled| state::source_connection_id(toggled) == id)
            .and_then(|toggled| toggled.segment)
            .expect("switched above");
        if segment.is_segmented
            && let Some(&first) = tie_layout
                .auto_segment_rows
                .get(&id)
                .and_then(|rows| rows.first())
        {
            segment.segment_row = first;
            segment.after_row = None;
        } else if segment.is_segmented
            && segment.segment_row == 0.0
            && let Some((start, end)) = geometry::connection_endpoints_at(
                connection,
                &node_rects,
                &input_indices,
                &input_slot_counts,
                &output_counts,
                zoom,
            )
        {
            let midpoint = ((start.0 + end.0) * 0.5, (start.1 + end.1) * 0.5);
            segment.segment_row = geometry::screen_to_model(rect, pan_state, midpoint).1;
        }
        set_connection_segment_edit(state, view_key, connection, Some(segment));
    }
    true
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct PatchCacheKey {
    path: PathBuf,
    effect_intent: bool,
    library_root: Option<PathBuf>,
}

struct PatchCacheEntry {
    source_mtime: Option<std::time::SystemTime>,
    sidecar_mtime: Option<std::time::SystemTime>,
    library_fingerprint: u64,
    version: u64,
    patch: std::sync::Arc<Patch>,
}

fn file_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

pub(super) fn load_patch_from_props(
    props: &HashMap<String, Value>,
) -> Result<(PathBuf, Patch), String> {
    let (path, _, patch) = load_patch_arc_from_props(props)?;
    Ok((path, (*patch).clone()))
}

pub(in crate::widget_render::patcher) fn load_patch_arc_from_props(
    props: &HashMap<String, Value>,
) -> Result<(PathBuf, u64, std::sync::Arc<Patch>), String> {
    let path = prop_str(props, "path")
        .or_else(|| prop_str(props, "file"))
        .ok_or_else(|| "patcher requires :path".to_string())?;
    let path = PathBuf::from(path);
    // An unsaved Code → Patch switch outranks the files on disk.
    if let Some((version, patch)) = staged_patch_for_path_versioned(&path) {
        return Ok((path, version, patch));
    }
    let intent = patcher_intent_from_props(props);
    let library_root = defmacro_library_root_for_props(props);
    let library_fingerprint = library_root
        .as_deref()
        .map(|root| cached_defmacro_library(root).0)
        .unwrap_or(0);
    let key = PatchCacheKey {
        path: path.clone(),
        effect_intent: intent == PatcherIntent::Effect,
        library_root,
    };
    let source_mtime = file_mtime(&path);
    let sidecar_mtime = file_mtime(&sidecar::sidecar_path_for_source(&path));
    let cached = PATCH_LOAD_CACHE.with(|cache| {
        cache.borrow().get(&key).and_then(|entry| {
            (source_mtime.is_some()
                && entry.source_mtime == source_mtime
                && entry.sidecar_mtime == sidecar_mtime
                && entry.library_fingerprint == library_fingerprint)
                .then(|| (entry.version, std::sync::Arc::clone(&entry.patch)))
        })
    });
    if let Some((version, patch)) = cached {
        return Ok((path, version, patch));
    }
    // The graph payload is authoritative for patch-authored items (spec
    // §4.1b): distinct models print to identical lisp, so reconstructing the
    // graph by parsing is a guess. Everything else — agent-authored code,
    // ejected items, pre-v3 sidecars — still opens by projecting the source.
    let patch = match sidecar::load_authored_patch(&path) {
        Some(mut patch) => {
            if let Some(library) = defmacro_library_for_props(props) {
                lisp::resolve_library_macros(&mut patch, &library, intent);
            }
            lisp::resolve_node_operators(&mut patch);
            patch
        }
        None => {
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("failed to read '{}': {error}", path.display()))?;
            let mut patch = parse_patch_source_for_props(&source, intent, props)?;
            sidecar::apply_or_materialize(&path, &mut patch)?;
            patch
        }
    };
    // apply_or_materialize may have just written the sidecar; stamp after it ran.
    let sidecar_mtime = file_mtime(&sidecar::sidecar_path_for_source(&path));
    let version = next_patch_load_version();
    let patch = std::sync::Arc::new(patch);
    PATCH_LOAD_CACHE.with(|cache| {
        cache.borrow_mut().insert(
            key,
            PatchCacheEntry {
                source_mtime,
                sidecar_mtime,
                library_fingerprint,
                version,
                patch: std::sync::Arc::clone(&patch),
            },
        );
    });
    Ok((path, version, patch))
}

/// Return the materialized interactive patch for `(key, props, interaction_state)`
/// from cache when neither the underlying loaded patch nor the patcher's
/// edit/view/text-edit revision has changed.
pub(in crate::widget_render::patcher) fn load_materialized_patch_for_props(
    key: u64,
    props: &HashMap<String, Value>,
    interaction_state: &state::PatcherInteractionState,
) -> Result<(PathBuf, std::sync::Arc<Patch>, std::sync::Arc<Patch>, String), String> {
    let (path, root_version, root_patch) = load_patch_arc_from_props(props)?;
    let patch_revision = state::patcher_patch_revision(key);
    let cache_key = MaterializedPatchKey {
        state_key: key,
        root_version,
        patch_revision,
    };
    if let Some((view_key, patch)) = MATERIALIZED_PATCH_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&cache_key)
            .map(|entry| (entry.view_key.clone(), std::sync::Arc::clone(&entry.patch)))
    }) {
        return Ok((path, root_patch, patch, view_key));
    }
    let view_key = active_patcher_view_key(interaction_state);
    let active = active_patcher_patch(&root_patch, interaction_state);
    let materialized = std::sync::Arc::new(patch_with_interaction_state(
        active,
        interaction_state,
        &view_key,
    ));
    MATERIALIZED_PATCH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MATERIALIZED_PATCH_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(
            cache_key,
            MaterializedPatchEntry {
                view_key: view_key.clone(),
                patch: std::sync::Arc::clone(&materialized),
            },
        );
    });
    Ok((path, root_patch, materialized, view_key))
}

pub(in crate::widget_render::patcher) fn persist_patcher_layout(
    node: &LayoutNode,
    state: &state::PatcherInteractionState,
) -> Result<(), String> {
    let (path, root_patch) = load_patch_from_props(&node.props)?;
    sidecar::save_current_layout(&path, &root_patch, state)
}

/// Measure every string a bubble might render, so the render pass can wrap them
/// (it can only wrap text whose glyph widths are already cached on this thread).
fn cache_agentic_bubble_text_widths(bubble: &state::AgenticBubble, ctx: &MeasureCtx<'_>) {
    cache_text_widths(bubble.body_text(), 13.0, ctx);
    // The prompt is measured even once an answer has replaced it: the answer's
    // arrival eases the box out of the prompt's layout, so that layout has to
    // stay wrappable for the length of the transition.
    cache_text_widths(bubble.prompt_text(), 13.0, ctx);
    if matches!(bubble.state, state::AgenticBubbleState::Editing) {
        cache_text_widths(bubble.prompt.clone(), 13.0, ctx);
    }
    // The follow-up box only exists under a settled answer, but its strings are
    // measured unconditionally so the box is wrappable on the very first frame
    // the answer lands on.
    cache_text_widths(bubble.follow_up_text(), 13.0, ctx);
    cache_text_widths(bubble.follow_up.clone(), 13.0, ctx);
}

fn cache_patcher_text_widths(node: &Value, ctx: &MeasureCtx<'_>) {
    if ctx.text_measurer.is_none() {
        return;
    }
    let Some(props) = owned_props_from_value(node) else {
        return;
    };
    let key = patcher_state_key_from_parts(get_stable_widget_id(node), &props);
    let interaction_state = get_patcher_interaction_state(key);
    let Ok((_, _, patch, _)) =
        load_materialized_patch_for_props(key, &props, &interaction_state)
    else {
        return;
    };
    let mut inbound_by_node: HashMap<&str, std::collections::HashSet<usize>> = HashMap::new();
    for connection in &patch.connections {
        inbound_by_node
            .entry(connection.to_node.as_str())
            .or_default()
            .insert(connection.to_input);
    }
    let empty_slots = std::collections::HashSet::new();
    for patch_node in &patch.nodes {
        let font_size = display::node_font_size(patch_node);
        cache_text_widths(node_display_label(patch_node), font_size, ctx);
        // A comment draws its body, the marker dropped, wrapped by these.
        if patch_node.kind == NodeKind::Comment {
            cache_text_widths(
                comment::comment_body(&patch_node.label).to_string(),
                font_size,
                ctx,
            );
        }
        // What the box draws and is sized for; differs from the display label
        // only for probes (`number~` + the reserved value field).
        let probe = probe::ProbeAttrs::of(patch_node);
        if probe.is_some() {
            cache_text_widths(
                display::build_node_header_label(patch_node, probe.as_ref()).text,
                font_size,
                ctx,
            );
            cache_text_widths(
                display::node_width_label(patch_node, probe.as_ref()),
                font_size,
                ctx,
            );
        }
        // Double-click places its caret in the editable text, which spells
        // out cabled slots the label leaves off (`biquad ?`), so it needs
        // its own advances.
        let inbound = inbound_by_node
            .get(patch_node.id.as_str())
            .unwrap_or(&empty_slots);
        let editable = display::editable_node_text(patch_node, inbound);
        cache_text_widths(editable, font_size, ctx);
    }
    if let Some(tooltip) = interaction_state
        .hovered_input_port
        .as_ref()
        .and_then(|port| render::input_port_tooltip(&patch, port))
        .or_else(|| {
            interaction_state
                .hovered_output_port
                .as_ref()
                .and_then(|port| render::output_port_tooltip(&patch, port))
        })
        .or_else(|| {
            interaction_state
                .hovered_label_arg
                .as_ref()
                .and_then(|arg| render::input_port_tooltip(&patch, arg))
        })
    {
        cache_text_widths(preview(&tooltip, 48), 10.5, ctx);
    }
    if let Some(edit) = interaction_state.text_edit {
        if let Some(edit_node) = patch.nodes.iter().find(|node| node.id == edit.node_id) {
            cache_text_widths(edit.text, display::node_font_size(edit_node), ctx);
        }
    }
    for bubble in interaction_state.agentic_bubbles.values() {
        cache_agentic_bubble_text_widths(bubble, ctx);
    }
}

fn owned_props_from_value(node: &Value) -> Option<HashMap<String, Value>> {
    let Value::Map(map) = node else {
        return None;
    };
    Some(
        map.iter()
            .map(|(key, value)| (key.clone(), value.borrow().clone()))
            .collect(),
    )
}

pub(super) fn prop_str(props: &HashMap<String, Value>, key: &str) -> Option<String> {
    props.get(key).and_then(|value| match value {
        Value::String(value) | Value::Keyword(value) | Value::Symbol(value) => Some(value.clone()),
        _ => None,
    })
}
