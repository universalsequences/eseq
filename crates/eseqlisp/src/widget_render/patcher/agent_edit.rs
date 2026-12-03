//! Agent-pane DGenLisp-first patch reader and incremental editor.
//!
//! Lets the agent read the live in-memory patch as canonical DGenLisp (plus
//! unwired boxes and active view state) and apply incremental edits expressed
//! in DGenLisp forms:
//! - New `param` / `def` / `make-history` / `out` forms project through
//!   [`Projector`] against the existing patch's symbols, get laid out as a
//!   cohesive mini-DAG, and land in the nearest collision-free open space near
//!   their splice anchors without moving any existing boxes, ties, or comments.
//! - Re-defining an existing binding (`(def mul-1 …)`, `(param cutoff …)`,
//!   `(out … 1)`, `(write-history fb …)`) updates that box in-place, preserving
//!   its position, outgoing cables, and untouched incoming cables/ties.
//! - A new `(defmacro name …)` creates a local subpatch purely in
//!   [`PatchEditState`] (no disk write, undoable with Cmd+Z) and drops a loose
//!   instance box on open space if nothing in `forms` instantiates it; an
//!   existing `(defmacro name …)` replaces its body in-place.
//! - Everything commits in a single `PatchEditState` write so one Cmd+Z undoes
//!   the whole edit, and fails atomically before mutating state if any form is
//!   unprojectable or introduces a forward cycle.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

use crate::layout::LayoutNode;
use crate::parser::{ASTParser, Expression, Parser, format_expression};

use super::connect::inlet_name;
use super::display::{node_display_label, node_size_for_ports};
use super::generate::{self, GENERATED_HEADER, label_attribute};
use super::geometry::{patch_input_indices, patch_input_slot_counts, patch_output_counts};
use super::layout;
use super::lisp::{label_attributes_suffix, param_short_name, symbol_at};
use super::model::{
    ArgValue, BindingTarget, ConnectionKind, InlineInput, InputPortRef, InputPresentation,
    MacroOrigin, MacroPatch, MacroSignature, NodeKind, OutputPortRef, Patch, PatchNode,
    PatcherIntent, SourceOwner, hidden_inline_node_ids,
};
use super::project::{FragmentSeed, Projector};
use super::sidecar;
use super::state::{
    self, PatcherConnectionOrigin, PatcherInteractionState, PatcherMacroEdit, PatcherNodeOrigin,
    active_patcher_view_key, allocate_created_connection_with_kind,
    allocate_created_node_avoiding, allocate_named_created_node, connection_id_from_ports,
    delete_connection_edit_or_mark_deleted, discard_macro_view_edits, ensure_source_node_edit,
    input_presentation_key, macro_signatures_with_visual_edits, node_edit_key,
    prune_unreferenced_created_macros, source_connection_id,
};

const SEED_NODE_PREFIX: &str = "__existing__::";
const MISSING_INPUT_SENTINEL: &str = "__patcher_missing_input__";
const OBSTACLE_MARGIN_X: f32 = 1.5;
const OBSTACLE_MARGIN_Y: f32 = 1.5;
const PARAM_COLLISION_MARGIN_X: f32 = 0.5;
const PARAM_COLLISION_MARGIN_Y: f32 = 0.35;
const LOOSE_MACRO_GAP_X: f32 = 3.0;
const ANCHOR_VERTICAL_GAP: f32 = 3.0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentPatchEditReport {
    pub summary: String,
    pub added_nodes: Vec<String>,
    pub updated_nodes: Vec<String>,
    pub removed_nodes: Vec<String>,
    pub added_macros: Vec<String>,
    pub updated_macros: Vec<String>,
    pub loose_macro_instances: Vec<(String, String)>,
}

/// Read the live in-memory patch for a visible patcher widget as canonical
/// DGenLisp plus unwired boxes and view metadata.
pub fn read_live_patch_for_agent(node: &LayoutNode) -> Result<String, String> {
    if node.widget_type != "patcher" {
        return Err("target widget is not a patcher".to_string());
    }
    let (path, base_root) = super::load_patch_from_props(&node.props)?;
    let intent = super::patcher_intent_from_props(&node.props);
    let interaction = state::get_patcher_interaction_state(state::patcher_state_key(node));
    let visible = sidecar::root_patch_with_interaction(&base_root, &interaction);
    format_live_patch_for_agent(&path, intent, &visible, &interaction)
}

/// Apply a DGenLisp-first incremental edit to the live patcher widget in one
/// atomic, Cmd+Z-undoable `PatchEditState` commit. Never writes to disk.
pub fn edit_live_patch_for_agent(
    node: &LayoutNode,
    forms_source: &str,
    remove_ids: &[String],
) -> Result<AgentPatchEditReport, String> {
    if node.widget_type != "patcher" {
        return Err("target widget is not a patcher".to_string());
    }
    let (_path, base_root) = super::load_patch_from_props(&node.props)?;
    let intent = super::patcher_intent_from_props(&node.props);
    let key = state::patcher_state_key(node);
    let current = state::get_patcher_interaction_state(key);
    let (next_interaction, report) =
        apply_patch_edit_to_state(&base_root, intent, &current, forms_source, remove_ids)?;
    state::set_patcher_interaction_state(key, next_interaction);
    Ok(report)
}

/// Exact correspondence between the canonical emitted DGenLisp and live root
/// patch nodes.
struct LivePatchIndex {
    emitted_source: String,
    /// Emitted symbol (binding name or destructured outlet name) -> `(live_node_id, output_idx)`.
    symbol_to_port: HashMap<String, (String, usize)>,
    /// Emitted binding name OR live node id -> `live_node_id`.
    binding_to_node: HashMap<String, String>,
    /// Destructured output tuple names -> `live_node_id` for multi-output nodes.
    outputs_to_node: HashMap<Vec<String>, String>,
    /// `live_node_id` -> emitted binding name.
    node_to_binding: HashMap<String, String>,
    /// `live_node_id` -> emitted destructured outlet names (multi-output nodes).
    node_to_outputs: HashMap<String, Vec<String>>,
    /// Canonical or short param name -> live `Param` node id.
    param_name_to_node: HashMap<String, String>,
    /// Emitted history name -> live `History` node id.
    history_name_to_node: HashMap<String, String>,
    /// `(channel, modulator_slot)` -> live `Out` node id.
    out_key_to_node: HashMap<(usize, Option<usize>), String>,
    /// Omitted (unwired/incomplete) root node ids.
    omitted_node_ids: HashSet<String>,
}

impl LivePatchIndex {
    fn build(visible: &Patch, intent: PatcherIntent) -> Result<Self, String> {
        let generated = generate::generate_patch_source(visible, intent)?;
        let mut symbol_to_port = HashMap::new();
        let mut binding_to_node = HashMap::new();
        let mut outputs_to_node = HashMap::new();
        let mut param_name_to_node = HashMap::new();
        let mut history_name_to_node = HashMap::new();
        let mut out_key_to_node = HashMap::new();

        let hidden = hidden_inline_node_ids(visible);
        let mut short_param_counts: HashMap<String, usize> = HashMap::new();
        for node in &visible.nodes {
            if let Some(param) = node.param.as_ref() {
                *short_param_counts
                    .entry(param_short_name(&param.name).to_string())
                    .or_default() += 1;
            }
        }

        for node in &visible.nodes {
            if hidden.contains(&node.id)
                || matches!(node.kind, NodeKind::Comment | NodeKind::MacroDefinition)
            {
                continue;
            }
            binding_to_node.insert(node.id.clone(), node.id.clone());

            if let Some(param) = node.param.as_ref() {
                param_name_to_node.insert(param.name.clone(), node.id.clone());
                let short = param_short_name(&param.name);
                if short_param_counts.get(short).copied().unwrap_or(0) == 1 {
                    param_name_to_node
                        .entry(short.to_string())
                        .or_insert_with(|| node.id.clone());
                }
            }
            if node.kind == NodeKind::Out {
                out_key_to_node.insert(
                    (out_channel(node), out_modulator_slot(node)),
                    node.id.clone(),
                );
            }

            if generated.root_omitted_node_ids.contains(&node.id) {
                // Omitted (unwired/incomplete) nodes still register by live id
                // so the agent can reference or remove them cleanly.
                if node.outputs.len() <= 1 {
                    symbol_to_port
                        .entry(node.id.clone())
                        .or_insert_with(|| (node.id.clone(), 0));
                }
                continue;
            }

            if let Some(outputs) = generated.root_output_names.get(&node.id) {
                outputs_to_node.insert(outputs.clone(), node.id.clone());
                for (idx, name) in outputs.iter().enumerate() {
                    symbol_to_port.insert(name.clone(), (node.id.clone(), idx));
                }
            }
            if let Some(binding) = generated.root_binding_names.get(&node.id) {
                binding_to_node.insert(binding.clone(), node.id.clone());
                if !generated.root_output_names.contains_key(&node.id) {
                    symbol_to_port.insert(binding.clone(), (node.id.clone(), 0));
                }
                if node.kind == NodeKind::History {
                    history_name_to_node.insert(binding.clone(), node.id.clone());
                    history_name_to_node
                        .entry(node.id.clone())
                        .or_insert_with(|| node.id.clone());
                }
            }
        }

        // Also expose live ids as fallback symbol sources when not shadowed.
        for node in &visible.nodes {
            if hidden.contains(&node.id)
                || matches!(
                    node.kind,
                    NodeKind::Comment | NodeKind::MacroDefinition | NodeKind::Out
                )
            {
                continue;
            }
            symbol_to_port
                .entry(node.id.clone())
                .or_insert_with(|| (node.id.clone(), 0));
        }

        Ok(Self {
            emitted_source: generated.source,
            symbol_to_port,
            binding_to_node,
            outputs_to_node,
            node_to_binding: generated.root_binding_names,
            node_to_outputs: generated.root_output_names,
            param_name_to_node,
            history_name_to_node,
            out_key_to_node,
            omitted_node_ids: generated.root_omitted_node_ids,
        })
    }

    fn resolve_node_id(&self, name_or_id: &str) -> Option<String> {
        self.binding_to_node
            .get(name_or_id)
            .or_else(|| self.param_name_to_node.get(name_or_id))
            .or_else(|| self.history_name_to_node.get(name_or_id))
            .cloned()
    }
}

pub(super) fn format_live_patch_for_agent(
    path: &Path,
    intent: PatcherIntent,
    visible: &Patch,
    interaction: &PatcherInteractionState,
) -> Result<String, String> {
    let index = LivePatchIndex::build(visible, intent)?;
    let kind = match intent {
        PatcherIntent::Instrument => "instrument",
        PatcherIntent::Effect => "effect",
    };
    let view_key = active_patcher_view_key(interaction);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Patch: {} ({kind}, active view: {view_key})",
        path.display()
    );

    if !interaction.selected_nodes.is_empty() {
        let mut selected: Vec<String> = interaction
            .selected_nodes
            .iter()
            .filter_map(|id| {
                let node = visible.nodes.iter().find(|n| &n.id == id)?;
                let label = node_display_label(node);
                if let Some(outputs) = index.node_to_outputs.get(id) {
                    Some(format!("{id} (`{label}`, outlets: {})", outputs.join(" ")))
                } else if let Some(binding) = index.node_to_binding.get(id)
                    && binding != id
                {
                    Some(format!("{id} (`{label}`, def `{binding}`)"))
                } else {
                    Some(format!("{id} (`{label}`)"))
                }
            })
            .collect();
        selected.sort();
        if !selected.is_empty() {
            let _ = writeln!(out, "Selected boxes: {}", selected.join("; "));
        }
    }
    if let Some(cable) = interaction.selected_cable.as_deref() {
        let _ = writeln!(out, "Selected cable: {cable}");
    }

    let body = index
        .emitted_source
        .strip_prefix(GENERATED_HEADER)
        .unwrap_or(&index.emitted_source)
        .trim();
    let _ = writeln!(out, "\n```lisp\n{body}\n```");

    let mut multi_out: Vec<(&String, &Vec<String>)> = index.node_to_outputs.iter().collect();
    multi_out.sort_by(|(a, _), (b, _)| a.cmp(b));
    if !multi_out.is_empty() {
        let _ = writeln!(
            out,
            "\nMulti-output boxes (reference outlet names in DGenLisp, or box id in `remove`):"
        );
        for (node_id, outputs) in multi_out {
            let label = visible
                .nodes
                .iter()
                .find(|n| &n.id == node_id)
                .map(node_display_label)
                .unwrap_or_default();
            let _ = writeln!(out, "- {node_id} (`{label}`) -> ({})", outputs.join(" "));
        }
    }

    let hidden = hidden_inline_node_ids(visible);
    let mut unwired: Vec<&PatchNode> = visible
        .nodes
        .iter()
        .filter(|node| index.omitted_node_ids.contains(&node.id))
        .filter(|node| !hidden.contains(&node.id))
        .filter(|node| !matches!(node.kind, NodeKind::Comment | NodeKind::MacroDefinition))
        .collect();
    unwired.sort_by(|a, b| a.id.cmp(&b.id));
    if !unwired.is_empty() {
        let _ = writeln!(
            out,
            "\nUnwired boxes on canvas (not yet in DGenLisp above):"
        );
        for node in unwired {
            let inlets = (0..node.args.len())
                .map(|idx| inlet_name(visible, node, idx))
                .collect::<Vec<_>>()
                .join(", ");
            let outlets = node.outputs.join(", ");
            let _ = writeln!(
                out,
                "- {} (`{}`)  inlets: ({inlets})  outlets: ({outlets})",
                node.id,
                node_display_label(node)
            );
        }
    }

    let mut comments: Vec<&PatchNode> = visible
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Comment)
        .collect();
    comments.sort_by(|a, b| a.id.cmp(&b.id));
    if !comments.is_empty() {
        let _ = writeln!(out, "\nComments on canvas:");
        for node in comments {
            let _ = writeln!(out, "- {}", node.label.trim());
        }
    }

    Ok(out.trim_end().to_string())
}

pub(super) fn apply_patch_edit_to_state(
    base_root: &Patch,
    intent: PatcherIntent,
    current: &PatcherInteractionState,
    forms_source: &str,
    remove_ids: &[String],
) -> Result<(PatcherInteractionState, AgentPatchEditReport), String> {
    let trimmed_forms = forms_source.trim();
    if trimmed_forms.is_empty() && remove_ids.is_empty() {
        return Err("Nothing to change: provide `forms` and/or `remove`.".to_string());
    }

    let mut next = current.clone();
    // Close any in-flight drag or text edit so the agent edit commits as one
    // clean undo step rather than coalescing into a half-finished user gesture.
    next.text_edit = None;
    next.drag = None;

    let visible = sidecar::root_patch_with_interaction(base_root, &next);
    let index = LivePatchIndex::build(&visible, intent)?;

    // Resolve removals up front so invalid names fail before touching anything.
    let mut resolved_removals: Vec<String> = Vec::new();
    let mut removal_set: HashSet<String> = HashSet::new();
    for raw_id in remove_ids {
        let id = index.resolve_node_id(raw_id.trim()).ok_or_else(|| {
            format!("`remove` names `{raw_id}`, which does not match any box in the patch")
        })?;
        if removal_set.insert(id.clone()) {
            resolved_removals.push(id);
        }
    }

    // Parse DGenLisp forms.
    let exprs = if trimmed_forms.is_empty() {
        Vec::new()
    } else {
        parse_dgen_forms(trimmed_forms)?
    };

    // Separate defmacros, imports, and root graph forms; reject unsupported
    // top-level syntax up front.
    let mut defmacro_forms: Vec<(String, String)> = Vec::new();
    let mut import_names: Vec<String> = Vec::new();
    let mut graph_exprs: Vec<Expression> = Vec::new();
    for expr in exprs {
        let Expression::List(items) = &expr else {
            return Err(format!(
                "unsupported top-level atom `{}`: expected a DGenLisp form like (def …), (param …), (out …), or (defmacro …)",
                format_expression(&expr)
            ));
        };
        let Some(head) = symbol_at(items, 0) else {
            return Err(format!(
                "top-level form `{}` has no operator name",
                format_expression(&expr)
            ));
        };
        match head {
            "defmacro" => {
                let name = symbol_at(items, 1)
                    .ok_or_else(|| "`defmacro` requires a macro name".to_string())?
                    .to_string();
                defmacro_forms.push((name, format_expression(&expr)));
            }
            "use-defmacro" => {
                let name = symbol_at(items, 1)
                    .ok_or_else(|| "`use-defmacro` requires a library macro name".to_string())?
                    .to_string();
                import_names.push(name);
            }
            "param" | "def" | "make-history" | "make-tensor-history" | "write-history"
            | "write-tensor-history" | "out" => {
                graph_exprs.push(expr);
            }
            other => {
                return Err(format!(
                    "top-level form `({other} …)` cannot be represented in the patch editor; use param, def, make-history, write-history, out, defmacro, or use-defmacro"
                ));
            }
        }
    }

    // Validate library imports against the default defmacro library.
    let default_library = crate::defmacro_library::default_library_root()
        .map(|root| super::cached_defmacro_library(&root).1);
    for import in &import_names {
        let exists_in_patch = visible.macros.iter().any(|m| m.name == *import);
        let exists_in_lib = default_library
            .as_ref()
            .is_some_and(|lib| lib.packages().contains_key(import));
        if !exists_in_patch && !exists_in_lib {
            return Err(format!(
                "unknown library macro `{import}` in `(use-defmacro {import})`"
            ));
        }
    }

    let mut report = AgentPatchEditReport::default();

    // Validate and stage defmacros in-memory (no disk write).
    let mut new_macro_names: Vec<String> = Vec::new();
    let mut validated_macro_prefix = String::new();
    for existing_local in visible
        .macros
        .iter()
        .filter(|m| matches!(m.origin, MacroOrigin::Local))
    {
        // Include existing local macros via their generated source so new macros
        // that call existing local macros validate cleanly.
        if let Some(def_src) = extract_defmacro_from_source(&index.emitted_source, &existing_local.name)
        {
            validated_macro_prefix.push_str(&def_src);
            validated_macro_prefix.push('\n');
        }
    }
    let mut validated_macro_patches: HashMap<String, MacroPatch> = HashMap::new();
    for (name, macro_source) in &defmacro_forms {
        let validation_source = format!("{validated_macro_prefix}\n{macro_source}\n");
        let parsed = super::parse_source_with_default_library(&validation_source, intent)?;
        let Some(macro_patch) = parsed.macros.into_iter().find(|m| m.name == *name) else {
            return Err(format!("`defmacro {name}` did not produce a macro definition"));
        };
        if !super::patch_is_fully_projectable(&macro_patch.patch) {
            return Err(format!(
                "`defmacro {name}` contains code the patch editor cannot draw: {}",
                macro_patch.patch.diagnostics.join("; ")
            ));
        }
        validated_macro_prefix.push_str(macro_source);
        validated_macro_prefix.push('\n');
        validated_macro_patches.insert(name.clone(), macro_patch);

        let existing = visible.macros.iter().find(|m| m.name == *name);
        match existing.map(|m| &m.origin) {
            Some(MacroOrigin::Local) => {
                next.edit_state
                    .replaced_macros
                    .insert(name.clone(), macro_source.clone());
                discard_macro_view_edits(&mut next, name);
                report.updated_macros.push(name.clone());
            }
            Some(MacroOrigin::Library { .. }) => {
                next.edit_state.forked_macros.insert(name.clone());
                next.edit_state
                    .replaced_macros
                    .insert(name.clone(), macro_source.clone());
                discard_macro_view_edits(&mut next, name);
                report.updated_macros.push(name.clone());
            }
            None => {
                next.edit_state.created_macros.insert(
                    name.clone(),
                    PatcherMacroEdit {
                        name: name.clone(),
                        instance_node_id: String::new(),
                        source: Some(macro_source.clone()),
                    },
                );
                discard_macro_view_edits(&mut next, name);
                new_macro_names.push(name.clone());
                report.added_macros.push(name.clone());
            }
        }
    }

    // Build effective macro signatures for fragment projection (existing + new/updated + library).
    let mut visible_with_macros = visible.clone();
    for (name, macro_patch) in &validated_macro_patches {
        match visible_with_macros
            .macros
            .iter_mut()
            .find(|existing| existing.name == *name)
        {
            Some(existing) => *existing = macro_patch.clone(),
            None => visible_with_macros.macros.push(macro_patch.clone()),
        }
    }
    let mut macro_signatures = macro_signatures_with_visual_edits(&visible_with_macros, &next);
    if let Some(lib) = default_library.as_ref() {
        for (name, pkg) in lib.packages() {
            if macro_signatures.contains_key(name) {
                continue;
            }
            if let Ok(parsed) = super::parse_patch_source(&pkg.source, intent)
                && let Some(macro_patch) = parsed.macros.into_iter().find(|m| m.name == *name)
            {
                macro_signatures.insert(
                    name.clone(),
                    MacroSignature {
                        params: macro_patch.params,
                        outputs: macro_patch.outputs,
                    },
                );
            }
        }
    }

    // Filter out redundant `(make-history name)` for histories that already exist.
    let filtered_graph_exprs: Vec<Expression> = graph_exprs
        .into_iter()
        .filter(|expr| {
            let Expression::List(items) = expr else {
                return true;
            };
            if matches!(
                symbol_at(items, 0),
                Some("make-history" | "make-tensor-history")
            ) && let Some(name) = symbol_at(items, 1)
                && let Some(existing_id) = index.history_name_to_node.get(name)
                && !removal_set.contains(existing_id)
            {
                return false;
            }
            true
        })
        .collect();

    // Project the root DGenLisp fragment against existing live symbols.
    let (seed, seed_ids) = build_fragment_seed(&visible, &index, &removal_set);
    let mut fragment = Projector::project_fragment(
        macro_signatures.clone(),
        intent,
        seed,
        &filtered_graph_exprs,
    );
    if !super::patch_is_fully_projectable(&fragment) {
        return Err(format!(
            "patch edit contains code the patch editor cannot draw: {}",
            fragment.diagnostics.join("; ")
        ));
    }
    super::collapse_inline_sums(&mut fragment);
    inline_anonymous_slot_constants(&mut fragment);

    let hidden_in_fragment = hidden_inline_node_ids(&fragment);

    // Track which fragment nodes update existing live nodes vs create new ones.
    let visible_nodes_by_id: HashMap<&str, &PatchNode> = visible
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut fragment_to_existing: HashMap<String, String> = HashMap::new();
    let mut existing_claimed: HashSet<String> = HashSet::new();
    let mut new_fragment_node_ids: Vec<String> = Vec::new();
    let mut instantiated_macros: HashSet<String> = HashSet::new();

    for node in &fragment.nodes {
        if seed_ids.contains(&node.id) || hidden_in_fragment.contains(&node.id) {
            continue;
        }
        if node.kind == NodeKind::MacroInstance {
            instantiated_macros.insert(node.op.clone());
        }
        if let Some(existing_id) = match_existing_live_node(
            node,
            &index,
            &visible_nodes_by_id,
            &removal_set,
            &existing_claimed,
        ) {
            existing_claimed.insert(existing_id.clone());
            fragment_to_existing.insert(node.id.clone(), existing_id);
        } else {
            new_fragment_node_ids.push(node.id.clone());
        }
    }

    // Apply removals first.
    if !resolved_removals.is_empty() {
        apply_node_removals(&mut next, &visible, "root", &removal_set);
        report.removed_nodes = resolved_removals.clone();
    }

    // Collect taken node ids across both base_root and edit_state so created
    // ids never collide with base_root nodes or deleted_nodes entries.
    let mut taken_node_ids: HashSet<String> = base_root
        .nodes
        .iter()
        .map(|n| n.id.clone())
        .chain(visible.nodes.iter().map(|n| n.id.clone()))
        .chain(next.edit_state.nodes.values().filter(|e| e.view_key == "root").map(|e| e.id.clone()))
        .collect();

    // Build obstacle rectangles from all surviving visible boxes (never moved!).
    let mut obstacles = surviving_obstacle_rects(&visible, &removal_set);

    // Split new fragment nodes into params vs DSP subgraph nodes.
    let fragment_nodes_by_id: HashMap<&str, &PatchNode> = fragment
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut new_param_ids: Vec<String> = Vec::new();
    let mut new_graph_ids: Vec<String> = Vec::new();
    for frag_id in &new_fragment_node_ids {
        let Some(node) = fragment_nodes_by_id.get(frag_id.as_str()) else {
            continue;
        };
        if node.kind == NodeKind::Param {
            new_param_ids.push(frag_id.clone());
        } else {
            new_graph_ids.push(frag_id.clone());
        }
    }

    // 1) Place new Param nodes neatly below existing params.
    let mut placed_positions: HashMap<String, (f32, f32)> = HashMap::new();
    place_new_param_nodes(
        &visible,
        &removal_set,
        &new_param_ids,
        &fragment_nodes_by_id,
        &mut obstacles,
        &mut placed_positions,
    );

    // 2) Auto-layout and place new DSP subgraph nodes in nearest collision-free space.
    place_new_subgraph_nodes(
        &visible,
        &fragment,
        &new_graph_ids,
        &fragment_to_existing,
        &mut obstacles,
        &mut placed_positions,
    );

    // Allocate final live ids for every fragment node.
    let mut frag_to_final_id: HashMap<String, String> = HashMap::new();
    for seed_id in &seed_ids {
        if let Some(live_id) = seed_id.strip_prefix(SEED_NODE_PREFIX) {
            frag_to_final_id.insert(seed_id.clone(), live_id.to_string());
        }
    }
    for (frag_id, existing_id) in &fragment_to_existing {
        frag_to_final_id.insert(frag_id.clone(), existing_id.clone());
    }

    let mut newly_created_frag_ids: Vec<(String, String)> = Vec::new();
    for frag_id in &new_fragment_node_ids {
        let Some(node) = fragment_nodes_by_id.get(frag_id.as_str()) else {
            continue;
        };
        let position = placed_positions
            .get(frag_id)
            .copied()
            .unwrap_or((4.0, 4.0));
        let final_id = if let Some(preferred) = preferred_semantic_id_for_new_node(node) {
            allocate_named_created_node(&mut next, "root", &preferred, position, &taken_node_ids)
        } else {
            allocate_created_node_avoiding(&mut next, "root", position, &taken_node_ids)
        };
        taken_node_ids.insert(final_id.clone());
        frag_to_final_id.insert(frag_id.clone(), final_id.clone());
        newly_created_frag_ids.push((frag_id.clone(), final_id.clone()));
        report.added_nodes.push(final_id);
    }

    // Helper: set editor text for both new and updated nodes.
    let inbound_cables = fragment_inbound_cables(&fragment, &hidden_in_fragment);
    let mut hoisted_constants: Vec<(String, String, usize)> = Vec::new();
    for (frag_id, final_id) in &newly_created_frag_ids {
        let Some(node) = fragment_nodes_by_id.get(frag_id.as_str()) else {
            continue;
        };
        let (text, hoisted_slot0) =
            editor_text_for_projected_node(node, &inbound_cables);
        if let Some(edit) = next
            .edit_state
            .nodes
            .get_mut(&node_edit_key("root", final_id))
        {
            edit.text = text;
        }
        if let Some(const_val) = hoisted_slot0 {
            hoisted_constants.push((const_val, final_id.clone(), 0));
        }
        // If this node instantiates a newly created macro whose instance_node_id
        // is not yet set, record it.
        if node.kind == NodeKind::MacroInstance
            && let Some(macro_edit) = next.edit_state.created_macros.get_mut(&node.op)
            && macro_edit.instance_node_id.is_empty()
        {
            macro_edit.instance_node_id = final_id.clone();
        }
    }

    // Update existing matched nodes in-place (preserving exact position/size!).
    let mut updated_existing_targets: HashSet<String> = HashSet::new();
    for (frag_id, existing_id) in &fragment_to_existing {
        let Some(frag_node) = fragment_nodes_by_id.get(frag_id.as_str()) else {
            continue;
        };
        let Some(existing_node) = visible_nodes_by_id.get(existing_id.as_str()) else {
            continue;
        };
        let (mut text, hoisted_slot0) =
            editor_text_for_projected_node(frag_node, &inbound_cables);
        // Preserve existing Out attributes (such as @name / @amp) when the
        // agent wrote a shorthand `(out sig 1)`.
        if frag_node.kind == NodeKind::Out
            && label_attribute(&text, "@name").is_none()
            && let Some(old_name) = label_attribute(&existing_node.label, "@name")
        {
            text.push_str(&format!(" @name {old_name}"));
        }
        if frag_node.kind == NodeKind::Out
            && label_attribute(&text, "@amp").is_none()
            && let Some(old_amp) = label_attribute(&existing_node.label, "@amp")
        {
            text.push_str(&format!(" @amp {old_amp}"));
        }
        let edit_key = node_edit_key("root", existing_id);
        if let Some(edit) = next.edit_state.nodes.get_mut(&edit_key) {
            edit.text = text;
        } else {
            ensure_source_node_edit(&mut next, "root", existing_node, text);
        }
        if let Some(const_val) = hoisted_slot0 {
            hoisted_constants.push((const_val, existing_id.clone(), 0));
        }
        updated_existing_targets.insert(existing_id.clone());
        report.updated_nodes.push(existing_id.clone());
    }

    // Materialize any slot-0 hoisted constants (rare, e.g. if slot 0 had a bare literal).
    for (const_val, target_id, target_slot) in hoisted_constants {
        let target_pos = next
            .edit_state
            .nodes
            .get(&node_edit_key("root", &target_id))
            .map(|e| e.position)
            .or_else(|| visible_nodes_by_id.get(target_id.as_str()).map(|n| n.position))
            .unwrap_or((4.0, 4.0));
        let pos = find_collision_free_point(
            (target_pos.0, (target_pos.1 - 3.0).max(1.0)),
            (const_val.len().max(3) as f32 + 2.0, 1.5),
            &obstacles,
        );
        obstacles.push(Rect::from_pos_size(
            pos,
            (const_val.len().max(3) as f32 + 2.0, 1.5),
        ));
        let const_id = allocate_created_node_avoiding(&mut next, "root", pos, &taken_node_ids);
        taken_node_ids.insert(const_id.clone());
        if let Some(edit) = next
            .edit_state
            .nodes
            .get_mut(&node_edit_key("root", &const_id))
        {
            edit.text = const_val;
        }
        allocate_created_connection_with_kind(
            &mut next,
            "root",
            OutputPortRef {
                node_id: const_id,
                output_index: 0,
            },
            InputPortRef {
                node_id: target_id,
                input_index: target_slot,
            },
            ConnectionKind::Forward,
        );
    }

    // Reconcile incoming cables for updated existing nodes + add cables for new nodes
    // + update feedback cables for existing history nodes targeted by `write-history`.
    let mut desired_cables_by_target: HashMap<String, Vec<(String, usize, usize, ConnectionKind)>> =
        HashMap::new();
    let mut feedback_targets_touched: HashSet<String> = HashSet::new();

    for connection in &fragment.connections {
        if connection.presentation != InputPresentation::Cable {
            continue;
        }
        if hidden_in_fragment.contains(&connection.from_node)
            || hidden_in_fragment.contains(&connection.to_node)
        {
            continue;
        }
        let Some(from_id) = frag_to_final_id.get(&connection.from_node).cloned() else {
            continue;
        };
        let Some(to_id) = frag_to_final_id.get(&connection.to_node).cloned() else {
            continue;
        };
        if connection.kind == ConnectionKind::Feedback
            && visible_nodes_by_id
                .get(to_id.as_str())
                .is_some_and(|n| n.kind == NodeKind::History)
        {
            feedback_targets_touched.insert(to_id.clone());
        }
        desired_cables_by_target.entry(to_id).or_default().push((
            from_id,
            connection.from_output,
            connection.to_input,
            connection.kind,
        ));
    }

    // 1) Updated existing nodes: diff incoming cables so untouched cables keep
    //    their exact segment routing and ties.
    let visible_hidden = hidden_inline_node_ids(&visible);
    for target_id in &updated_existing_targets {
        let desired = desired_cables_by_target
            .remove(target_id)
            .unwrap_or_default();
        let desired_set: HashSet<(String, usize, usize)> = desired
            .iter()
            .map(|(from, fo, ti, _)| (from.clone(), *fo, *ti))
            .collect();

        // Collect existing non-hidden incoming cables on `target_id`.
        let mut existing_cables: HashMap<(String, usize, usize), String> = HashMap::new();
        for conn in &visible.connections {
            if conn.to_node != *target_id {
                continue;
            }
            // Hidden inline mod accessors are managed by `desugar_editor_mod_suffix_args`
            // / `prune_retyped_inline_mod_slots` from the node's text.
            if conn.presentation == InputPresentation::InlineModParam
                || visible_hidden.contains(&conn.from_node)
            {
                continue;
            }
            existing_cables.insert(
                (conn.from_node.clone(), conn.from_output, conn.to_input),
                source_connection_id(conn),
            );
        }

        // Delete cables that are no longer desired.
        for (edge_key, cable_id) in &existing_cables {
            if !desired_set.contains(edge_key) {
                delete_connection_edit_or_mark_deleted(&mut next, "root", cable_id);
            }
        }
        // Add cables that did not exist before.
        for (from_id, from_output, to_input, kind) in desired {
            let edge_key = (from_id.clone(), from_output, to_input);
            if !existing_cables.contains_key(&edge_key) {
                // Also drop any stale inline presentation override on this slot.
                next.edit_state
                    .input_presentations
                    .remove(&input_presentation_key("root", target_id, to_input));
                allocate_created_connection_with_kind(
                    &mut next,
                    "root",
                    OutputPortRef {
                        node_id: from_id,
                        output_index: from_output,
                    },
                    InputPortRef {
                        node_id: target_id.clone(),
                        input_index: to_input,
                    },
                    kind,
                );
            }
        }
    }

    // 2) Existing History nodes written via `(write-history fb expr)`.
    for history_id in &feedback_targets_touched {
        if updated_existing_targets.contains(history_id) {
            continue;
        }
        let desired = desired_cables_by_target
            .remove(history_id)
            .unwrap_or_default();
        let desired_set: HashSet<(String, usize, usize)> = desired
            .iter()
            .map(|(from, fo, ti, _)| (from.clone(), *fo, *ti))
            .collect();
        let mut existing_fb: HashMap<(String, usize, usize), String> = HashMap::new();
        for conn in &visible.connections {
            if conn.to_node == *history_id && conn.kind == ConnectionKind::Feedback {
                existing_fb.insert(
                    (conn.from_node.clone(), conn.from_output, conn.to_input),
                    source_connection_id(conn),
                );
            }
        }
        for (edge_key, cable_id) in &existing_fb {
            if !desired_set.contains(edge_key) {
                delete_connection_edit_or_mark_deleted(&mut next, "root", cable_id);
            }
        }
        for (from_id, from_output, to_input, kind) in desired {
            let edge_key = (from_id.clone(), from_output, to_input);
            if !existing_fb.contains_key(&edge_key) {
                allocate_created_connection_with_kind(
                    &mut next,
                    "root",
                    OutputPortRef {
                        node_id: from_id,
                        output_index: from_output,
                    },
                    InputPortRef {
                        node_id: history_id.clone(),
                        input_index: to_input,
                    },
                    kind,
                );
            }
        }
    }

    // 3) Newly created nodes: add all their incoming cables.
    for (_, final_id) in &newly_created_frag_ids {
        let Some(cables) = desired_cables_by_target.remove(final_id) else {
            continue;
        };
        let mut seen: HashSet<(String, usize, usize)> = HashSet::new();
        for (from_id, from_output, to_input, kind) in cables {
            if !seen.insert((from_id.clone(), from_output, to_input)) {
                continue;
            }
            allocate_created_connection_with_kind(
                &mut next,
                "root",
                OutputPortRef {
                    node_id: from_id,
                    output_index: from_output,
                },
                InputPortRef {
                    node_id: final_id.clone(),
                    input_index: to_input,
                },
                kind,
            );
        }
    }

    // 4) Drop loose macro-instance boxes for brand-new defmacros that were not
    //    instantiated by `graph_exprs` (the Cmd+K macro-builder flow!).
    let uninstantiated_new_macros: Vec<String> = new_macro_names
        .into_iter()
        .filter(|name| !instantiated_macros.contains(name))
        .collect();
    if !uninstantiated_new_macros.is_empty() {
        let anchor = loose_macro_anchor(&visible, &next);
        let mut cursor_x = anchor.0;
        let row_y = anchor.1;
        for macro_name in uninstantiated_new_macros {
            let sig = macro_signatures.get(&macro_name);
            let in_count = sig.map(|s| s.params.len()).unwrap_or(1);
            let out_count = sig.map(|s| s.outputs.len()).unwrap_or(1);
            let width = (macro_name.len() as f32 + 4.0)
                .max(in_count.max(out_count) as f32 * 2.4 + 2.0);
            let size = (width, 1.5);
            let pos = find_collision_free_point((cursor_x, row_y), size, &obstacles);
            obstacles.push(Rect::from_pos_size(pos, size));
            cursor_x = pos.0 + size.0 + LOOSE_MACRO_GAP_X;

            let instance_id = allocate_named_created_node(
                &mut next,
                "root",
                &macro_name,
                pos,
                &taken_node_ids,
            );
            taken_node_ids.insert(instance_id.clone());
            if let Some(edit) = next
                .edit_state
                .nodes
                .get_mut(&node_edit_key("root", &instance_id))
            {
                edit.text = macro_name.clone();
            }
            if let Some(macro_edit) = next.edit_state.created_macros.get_mut(&macro_name) {
                macro_edit.instance_node_id = instance_id.clone();
            }
            report
                .loose_macro_instances
                .push((macro_name, instance_id));
        }
    }

    // Prune any session-created macros whose last instance was removed.
    prune_unreferenced_created_macros(&mut next);

    // Transactional validation: materialize the resulting visible patch and
    // confirm it has no forward cycle and generates valid canonical DGenLisp.
    let mut next_visible = sidecar::root_patch_with_interaction(base_root, &next);
    if let Some(cycle) = find_forward_cycle(&next_visible) {
        return Err(format!(
            "patch edit would create a feedback cycle without a history node: {}",
            cycle.join(" -> ")
        ));
    }
    generate::generate_patch_source(&next_visible, intent)?;

    // Route crisp orthogonal segments for all newly created cables while
    // leaving every existing segmented cable and box position untouched.
    layout::route_unsegmented_cables(&mut next_visible);
    let routed_segments: HashMap<(String, usize, String, usize), super::model::CableSegmentInfo> =
        next_visible
            .connections
            .iter()
            .filter_map(|conn| {
                let seg = conn.segment?;
                Some((
                    (
                        conn.from_node.clone(),
                        conn.from_output,
                        conn.to_node.clone(),
                        conn.to_input,
                    ),
                    seg,
                ))
            })
            .collect();
    for edit in next.edit_state.connections.values_mut() {
        if edit.view_key != "root"
            || edit.segment.is_some()
            || !matches!(edit.origin, PatcherConnectionOrigin::Created { .. })
        {
            continue;
        }
        let key = (
            edit.from.node_id.clone(),
            edit.from.output_index,
            edit.to.node_id.clone(),
            edit.to.input_index,
        );
        if let Some(segment) = routed_segments.get(&key) {
            edit.segment = Some(*segment);
        }
    }

    report.summary = format_edit_summary(&report);
    Ok((next, report))
}

/// Fold projector-hoisted anonymous `NodeKind::Constant` boxes (`1`, `0`, `0.5`)
/// back into their consumer's inline arguments for slots `>= 1` so calls like
/// `(adsr gate trigger 1 pd_decay 0 pd_decay)` render as one clean box
/// `adsr ? ? 1 pd_decay 0 pd_decay` instead of spawning stray number boxes.
/// Slot 0 stays cabled because Max-style node text reserves slot 0 for a cable.
pub(super) fn inline_anonymous_slot_constants(patch: &mut Patch) {
    let mut incoming_per_slot: HashMap<(&str, usize), usize> = HashMap::new();
    let mut outgoing_per_node: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, conn) in patch.connections.iter().enumerate() {
        *incoming_per_slot
            .entry((conn.to_node.as_str(), conn.to_input))
            .or_default() += 1;
        outgoing_per_node
            .entry(conn.from_node.as_str())
            .or_default()
            .push(idx);
    }

    let nodes_by_id: HashMap<&str, &PatchNode> = patch
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();

    let mut inlined_constants: HashSet<String> = HashSet::new();
    let mut updates: Vec<(String, usize, String)> = Vec::new();
    for node in &patch.nodes {
        if node.kind != NodeKind::Constant {
            continue;
        }
        let is_slot_constant = matches!(
            node.source.as_ref().map(|s| &s.owner),
            Some(SourceOwner::ArgumentSlot { .. })
        );
        if !is_slot_constant {
            continue;
        }
        let Some(out_edges) = outgoing_per_node.get(node.id.as_str()) else {
            continue;
        };
        if out_edges.len() != 1 {
            continue;
        }
        let conn = &patch.connections[out_edges[0]];
        if conn.kind != ConnectionKind::Forward
            || conn.presentation != InputPresentation::Cable
            || conn.to_input == 0
        {
            continue;
        }
        if incoming_per_slot
            .get(&(conn.to_node.as_str(), conn.to_input))
            .copied()
            .unwrap_or(0)
            != 1
        {
            continue;
        }
        let Some(target) = nodes_by_id.get(conn.to_node.as_str()) else {
            continue;
        };
        if !matches!(target.kind, NodeKind::Builtin | NodeKind::MacroInstance) {
            continue;
        }
        inlined_constants.insert(node.id.clone());
        updates.push((conn.to_node.clone(), conn.to_input, node.op.clone()));
    }

    if inlined_constants.is_empty() {
        return;
    }
    patch
        .connections
        .retain(|conn| !inlined_constants.contains(&conn.from_node));
    patch
        .nodes
        .retain(|node| !inlined_constants.contains(&node.id));
    for (target_id, slot, value) in updates {
        if let Some(target) = patch.nodes.iter_mut().find(|n| n.id == target_id) {
            if target.args.len() <= slot {
                target.args.resize(slot + 1, ArgValue::ConnectedExpr);
            }
            target.args[slot] = ArgValue::Literal(value);
        }
    }
}

fn parse_dgen_forms(source: &str) -> Result<Vec<Expression>, String> {
    let tokens = Parser::new(source.to_string())
        .parse()
        .map_err(|error| format!("DGenLisp syntax error: {error:?}"))?;
    ASTParser::new(tokens)
        .parse()
        .map_err(|error| format!("DGenLisp parse error: {error:?}"))
}

fn extract_defmacro_from_source(source: &str, macro_name: &str) -> Option<String> {
    let exprs = parse_dgen_forms(source).ok()?;
    for expr in exprs {
        if let Expression::List(items) = &expr
            && symbol_at(items, 0) == Some("defmacro")
            && symbol_at(items, 1) == Some(macro_name)
        {
            return Some(format_expression(&expr));
        }
    }
    None
}

fn build_fragment_seed(
    visible: &Patch,
    index: &LivePatchIndex,
    removed: &HashSet<String>,
) -> (FragmentSeed, HashSet<String>) {
    let hidden = hidden_inline_node_ids(visible);
    let mut seed_nodes = Vec::new();
    let mut seed_ids = HashSet::new();
    let mut short_param_refs: HashMap<String, Option<String>> = HashMap::new();

    for node in &visible.nodes {
        if removed.contains(&node.id)
            || hidden.contains(&node.id)
            || matches!(node.kind, NodeKind::Comment | NodeKind::MacroDefinition)
        {
            continue;
        }
        let seed_id = format!("{SEED_NODE_PREFIX}{}", node.id);
        seed_ids.insert(seed_id.clone());
        if let Some(param) = node.param.as_ref() {
            let short = param_short_name(&param.name).to_string();
            short_param_refs
                .entry(short)
                .and_modify(|entry| *entry = None)
                .or_insert_with(|| Some(param.name.clone()));
        }
        seed_nodes.push(PatchNode {
            id: seed_id,
            op: node.op.clone(),
            kind: node.kind,
            label: node.label.clone(),
            args: Vec::new(),
            outputs: node.outputs.clone(),
            position: node.position,
            width: node.width,
            height: node.height,
            param: node.param.clone(),
            inline_inputs: Vec::new(),
            synthesized: false,
            diagnostic: None,
            source: None,
        });
    }

    let mut symbol_sources = HashMap::new();
    for (sym, (live_id, out_idx)) in &index.symbol_to_port {
        if removed.contains(live_id) {
            continue;
        }
        let seed_id = format!("{SEED_NODE_PREFIX}{live_id}");
        if seed_ids.contains(&seed_id) {
            symbol_sources.insert(sym.clone(), (seed_id, *out_idx));
        }
    }
    for (param_name, live_id) in &index.param_name_to_node {
        if removed.contains(live_id) {
            continue;
        }
        let seed_id = format!("{SEED_NODE_PREFIX}{live_id}");
        if seed_ids.contains(&seed_id) {
            symbol_sources
                .entry(param_name.clone())
                .or_insert((seed_id, 0));
        }
    }

    let mut history_nodes = HashMap::new();
    for (hist_name, live_id) in &index.history_name_to_node {
        if removed.contains(live_id) {
            continue;
        }
        let seed_id = format!("{SEED_NODE_PREFIX}{live_id}");
        if seed_ids.contains(&seed_id) {
            history_nodes.insert(hist_name.clone(), seed_id);
        }
    }

    (
        FragmentSeed {
            nodes: seed_nodes,
            symbol_sources,
            unique_param_references: short_param_refs,
            history_nodes,
        },
        seed_ids,
    )
}

fn match_existing_live_node(
    frag_node: &PatchNode,
    index: &LivePatchIndex,
    visible_nodes: &HashMap<&str, &PatchNode>,
    removed: &HashSet<String>,
    already_claimed: &HashSet<String>,
) -> Option<String> {
    let candidate = match frag_node.kind {
        NodeKind::Param => {
            let param_name = frag_node.param.as_ref().map(|p| p.name.as_str())?;
            index.param_name_to_node.get(param_name).cloned()
        }
        NodeKind::Out => index
            .out_key_to_node
            .get(&(out_channel(frag_node), out_modulator_slot(frag_node)))
            .cloned(),
        NodeKind::Builtin | NodeKind::MacroInstance | NodeKind::Constant => {
            match frag_node.source.as_ref().map(|s| &s.owner) {
                Some(SourceOwner::BindingValue {
                    binding: BindingTarget::Symbol(name),
                    ..
                }) => index
                    .binding_to_node
                    .get(name)
                    .filter(|live_id| {
                        visible_nodes
                            .get(live_id.as_str())
                            .is_some_and(|n| {
                                !matches!(
                                    n.kind,
                                    NodeKind::In | NodeKind::Param | NodeKind::History | NodeKind::Out
                                )
                            })
                    })
                    .cloned(),
                Some(SourceOwner::BindingValue {
                    binding: BindingTarget::Destructuring(names),
                    ..
                }) => index.outputs_to_node.get(names).cloned(),
                _ => None,
            }
        }
        _ => None,
    }?;
    if removed.contains(&candidate) || already_claimed.contains(&candidate) {
        return None;
    }
    Some(candidate)
}

fn apply_node_removals(
    state: &mut PatcherInteractionState,
    visible: &Patch,
    view_key: &str,
    removals: &HashSet<String>,
) {
    // Delete any visible cables touching removed nodes so source-backed cables
    // are also recorded in `deleted_connections` and cut from cable ties.
    for conn in &visible.connections {
        if removals.contains(&conn.from_node) || removals.contains(&conn.to_node) {
            let cable_id = source_connection_id(conn);
            delete_connection_edit_or_mark_deleted(state, view_key, &cable_id);
        }
    }
    for node_id in removals {
        let edit_key = node_edit_key(view_key, node_id);
        let is_created = state
            .edit_state
            .nodes
            .get(&edit_key)
            .is_some_and(|edit| matches!(edit.origin, PatcherNodeOrigin::Created { .. }));
        state.edit_state.nodes.remove(&edit_key);
        if !is_created {
            state.edit_state.deleted_nodes.insert(edit_key);
        }
        state.selected_nodes.remove(node_id);
        state.touched_nodes.retain(|id| id != node_id);
    }
    state.edit_state.connections.retain(|_, edit| {
        edit.view_key != view_key
            || !(removals.contains(&edit.from.node_id) || removals.contains(&edit.to.node_id))
    });
    if let Some(selected_cable) = state.selected_cable.clone() {
        let still_valid = visible.connections.iter().any(|conn| {
            source_connection_id(conn) == selected_cable
                && !removals.contains(&conn.from_node)
                && !removals.contains(&conn.to_node)
        });
        if !still_valid {
            state.selected_cable = None;
        }
    }
    // Also drop created connections referencing removed nodes by port.
    let stale_created: Vec<String> = state
        .edit_state
        .connections
        .iter()
        .filter(|(_, edit)| {
            edit.view_key == view_key
                && matches!(edit.origin, PatcherConnectionOrigin::Created { .. })
                && (removals.contains(&edit.from.node_id) || removals.contains(&edit.to.node_id))
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in stale_created {
        let _ = connection_id_from_ports;
        state.edit_state.connections.remove(&key);
    }
}

fn preferred_semantic_id_for_new_node(node: &PatchNode) -> Option<String> {
    match node.kind {
        NodeKind::Param => node.param.as_ref().map(|p| p.name.clone()),
        NodeKind::History => Some(node.id.clone()),
        NodeKind::Builtin | NodeKind::MacroInstance | NodeKind::Constant => {
            match node.source.as_ref().map(|s| &s.owner) {
                Some(SourceOwner::BindingValue {
                    binding: BindingTarget::Symbol(name),
                    ..
                }) => Some(name.clone()),
                Some(SourceOwner::BindingValue {
                    binding: BindingTarget::Destructuring(_),
                    ..
                }) => Some(node.op.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn fragment_inbound_cables(
    fragment: &Patch,
    hidden: &HashSet<String>,
) -> HashSet<(String, usize)> {
    fragment
        .connections
        .iter()
        .filter(|c| c.presentation == InputPresentation::Cable)
        .filter(|c| !hidden.contains(&c.from_node) && !hidden.contains(&c.to_node))
        .map(|c| (c.to_node.clone(), c.to_input))
        .collect()
}

/// Convert a projected fragment `PatchNode` into the editor text expected by
/// `node_from_editor_text`. Returns `(editor_text, optional_slot0_hoisted_literal)`.
fn editor_text_for_projected_node(
    node: &PatchNode,
    inbound_cables: &HashSet<(String, usize)>,
) -> (String, Option<String>) {
    match node.kind {
        NodeKind::Param | NodeKind::Out | NodeKind::In => (node.label.trim().to_string(), None),
        NodeKind::History => (node_display_label(node), None),
        NodeKind::Constant => (node.op.clone(), None),
        NodeKind::Builtin | NodeKind::MacroInstance => {
            let is_cabled = |idx: usize| inbound_cables.contains(&(node.id.clone(), idx));
            let inline_at = |idx: usize| -> Option<&InlineInput> {
                node.inline_inputs.get(idx).and_then(|v| v.as_ref())
            };
            let literal_at = |idx: usize| -> Option<&str> {
                match node.args.get(idx) {
                    Some(ArgValue::Literal(val))
                        if val != "<expr>" && val != MISSING_INPUT_SENTINEL =>
                    {
                        Some(val.as_str())
                    }
                    _ => None,
                }
            };
            let highest_used = (0..node.args.len())
                .filter(|&idx| {
                    is_cabled(idx) || inline_at(idx).is_some() || literal_at(idx).is_some()
                })
                .next_back();
            let hoisted_slot0 = (!is_cabled(0) && inline_at(0).is_none())
                .then(|| literal_at(0).map(str::to_string))
                .flatten();

            let mut text = node.op.clone();
            if let Some(highest) = highest_used {
                for idx in 1..=highest {
                    text.push(' ');
                    if let Some(inline) = inline_at(idx) {
                        text.push_str(&inline.label());
                    } else if is_cabled(idx) {
                        text.push('?');
                    } else if let Some(val) = literal_at(idx) {
                        text.push_str(val);
                    } else {
                        text.push('?');
                    }
                }
            }
            if node.kind == NodeKind::Builtin {
                text.push_str(&label_attributes_suffix(&node.label));
            }
            (text, hoisted_slot0)
        }
        NodeKind::Comment | NodeKind::MacroDefinition | NodeKind::CodeIsland => {
            (node.label.clone(), None)
        }
    }
}

fn out_channel(node: &PatchNode) -> usize {
    node.args
        .iter()
        .find_map(|arg| match arg {
            ArgValue::Literal(v) => v.parse::<f64>().ok().map(|v| v as usize),
            _ => None,
        })
        .unwrap_or(1)
        .max(1)
}

fn out_modulator_slot(node: &PatchNode) -> Option<usize> {
    label_attribute(&node.label, "@modulator").and_then(|v| v.parse::<usize>().ok())
}

// ---------------------------------------------------------------------------
// Collision-free layout placement (never moves existing boxes)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn from_pos_size(pos: (f32, f32), size: (f32, f32)) -> Self {
        Self {
            x: pos.0,
            y: pos.1,
            w: size.0,
            h: size.1,
        }
    }

    fn intersects_with_margin(&self, other: &Rect, mx: f32, my: f32) -> bool {
        self.x - mx < other.x + other.w
            && self.x + self.w + mx > other.x
            && self.y - my < other.y + other.h
            && self.y + self.h + my > other.y
    }
}

fn surviving_obstacle_rects(visible: &Patch, removed: &HashSet<String>) -> Vec<Rect> {
    let hidden = hidden_inline_node_ids(visible);
    let input_indices = patch_input_indices(visible);
    let input_counts = patch_input_slot_counts(visible, &input_indices);
    let output_counts = patch_output_counts(visible);
    visible
        .nodes
        .iter()
        .filter(|node| !removed.contains(&node.id) && !hidden.contains(&node.id))
        .filter(|node| node.kind != NodeKind::MacroDefinition)
        .map(|node| {
            let ic = input_counts.get(&node.id).copied().unwrap_or(0);
            let oc = output_counts.get(&node.id).copied().unwrap_or(0);
            let size = node_size_for_ports(node, ic, oc);
            Rect::from_pos_size(node.position, size)
        })
        .collect()
}

fn place_new_param_nodes(
    visible: &Patch,
    removed: &HashSet<String>,
    new_param_ids: &[String],
    fragment_nodes: &HashMap<&str, &PatchNode>,
    obstacles: &mut Vec<Rect>,
    placed_positions: &mut HashMap<String, (f32, f32)>,
) {
    if new_param_ids.is_empty() {
        return;
    }
    let existing_params: Vec<&PatchNode> = visible
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Param && !removed.contains(&n.id))
        .collect();
    let (base_x, mut next_y) = if existing_params.is_empty() {
        (2.0, 2.0)
    } else {
        let min_x = existing_params
            .iter()
            .map(|n| n.position.0)
            .fold(f32::INFINITY, f32::min);
        let max_bottom = existing_params
            .iter()
            .map(|n| n.position.1 + node_size_for_ports(n, 0, 1).1)
            .fold(0.0_f32, f32::max);
        (min_x, max_bottom + layout::PARAM_STACK_VERTICAL_GAP)
    };

    for frag_id in new_param_ids {
        let Some(node) = fragment_nodes.get(frag_id.as_str()) else {
            continue;
        };
        let size = node_size_for_ports(node, 0, 1);
        let pos = find_collision_free_point_with_margin(
            (base_x, next_y),
            size,
            obstacles,
            (PARAM_COLLISION_MARGIN_X, PARAM_COLLISION_MARGIN_Y),
        );
        obstacles.push(Rect::from_pos_size(pos, size));
        placed_positions.insert(frag_id.clone(), pos);
        next_y = pos.1 + size.1 + layout::PARAM_STACK_VERTICAL_GAP;
    }
}

fn place_new_subgraph_nodes(
    visible: &Patch,
    fragment: &Patch,
    new_graph_ids: &[String],
    fragment_to_existing: &HashMap<String, String>,
    obstacles: &mut Vec<Rect>,
    placed_positions: &mut HashMap<String, (f32, f32)>,
) {
    if new_graph_ids.is_empty() {
        return;
    }
    let new_set: HashSet<&str> = new_graph_ids.iter().map(String::as_str).collect();
    let mut mini = Patch::default();
    for node in &fragment.nodes {
        if new_set.contains(node.id.as_str()) {
            mini.nodes.push(node.clone());
        }
    }
    for conn in &fragment.connections {
        if conn.presentation == InputPresentation::Cable
            && new_set.contains(conn.from_node.as_str())
            && new_set.contains(conn.to_node.as_str())
        {
            mini.connections.push(conn.clone());
        }
    }
    layout::assign_layout(&mut mini);

    // Measure normalized relative rects for each node in the mini-DAG.
    let mini_inputs = patch_input_indices(&mini);
    let mini_in_counts = patch_input_slot_counts(&mini, &mini_inputs);
    let mini_out_counts = patch_output_counts(&mini);

    let min_x = mini
        .nodes
        .iter()
        .map(|n| n.position.0)
        .fold(f32::INFINITY, f32::min);
    let min_y = mini
        .nodes
        .iter()
        .map(|n| n.position.1)
        .fold(f32::INFINITY, f32::min);
    let mut rel_rects: Vec<(String, Rect)> = Vec::with_capacity(mini.nodes.len());
    let mut sub_w = 0.0_f32;
    let mut sub_h = 0.0_f32;
    for node in &mini.nodes {
        let ic = mini_in_counts
            .get(&node.id)
            .copied()
            .unwrap_or(node.args.len());
        let oc = mini_out_counts
            .get(&node.id)
            .copied()
            .unwrap_or(node.outputs.len());
        let size = node_size_for_ports(node, ic, oc);
        let rx = node.position.0 - min_x;
        let ry = node.position.1 - min_y;
        sub_w = sub_w.max(rx + size.0);
        sub_h = sub_h.max(ry + size.1);
        rel_rects.push((node.id.clone(), Rect::from_pos_size((rx, ry), size)));
    }

    // Collect upstream and downstream existing anchor boxes in `visible`.
    let visible_by_id: HashMap<&str, &PatchNode> = visible
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();
    let resolve_existing = |frag_id: &str| -> Option<&PatchNode> {
        let live_id = frag_id
            .strip_prefix(SEED_NODE_PREFIX)
            .or_else(|| fragment_to_existing.get(frag_id).map(String::as_str))?;
        visible_by_id.get(live_id).copied()
    };

    let mut upstream_all: Vec<&PatchNode> = Vec::new();
    let mut upstream_signal: Vec<&PatchNode> = Vec::new();
    let mut downstream: Vec<&PatchNode> = Vec::new();
    for conn in &fragment.connections {
        if conn.presentation != InputPresentation::Cable {
            continue;
        }
        if new_set.contains(conn.to_node.as_str())
            && !new_set.contains(conn.from_node.as_str())
            && let Some(src) = resolve_existing(&conn.from_node)
        {
            upstream_all.push(src);
            if src.kind != NodeKind::Param {
                upstream_signal.push(src);
            }
        }
        if new_set.contains(conn.from_node.as_str())
            && !new_set.contains(conn.to_node.as_str())
            && let Some(dst) = resolve_existing(&conn.to_node)
        {
            downstream.push(dst);
        }
    }
    let upstream = if !upstream_signal.is_empty() {
        upstream_signal
    } else {
        upstream_all
    };

    let ideal_origin =
        compute_subgraph_ideal_origin(&upstream, &downstream, (sub_w, sub_h), obstacles);
    let avoid_below = (!downstream.is_empty()).then(|| {
        let min_dx = downstream
            .iter()
            .map(|n| n.position.0)
            .fold(f32::INFINITY, f32::min);
        let max_dx = downstream
            .iter()
            .map(|n| n.position.0 + node_size_for_ports(n, n.args.len(), n.outputs.len()).0)
            .fold(0.0_f32, f32::max);
        let min_dy = downstream
            .iter()
            .map(|n| n.position.1)
            .fold(f32::INFINITY, f32::min);
        Rect {
            x: min_dx,
            y: min_dy,
            w: (max_dx - min_dx).max(1.0),
            h: 1.0,
        }
    });
    let (tx, ty) = find_collision_free_group_origin(
        ideal_origin,
        &rel_rects,
        obstacles,
        (OBSTACLE_MARGIN_X, OBSTACLE_MARGIN_Y),
        avoid_below,
    );

    for (frag_id, rect) in rel_rects {
        let pos = (tx + rect.x, ty + rect.y);
        obstacles.push(Rect::from_pos_size(pos, (rect.w, rect.h)));
        placed_positions.insert(frag_id, pos);
    }
}

fn compute_subgraph_ideal_origin(
    upstream: &[&PatchNode],
    downstream: &[&PatchNode],
    sub_size: (f32, f32),
    obstacles: &[Rect],
) -> (f32, f32) {
    let center_x = |nodes: &[&PatchNode]| -> f32 {
        let sum: f32 = nodes
            .iter()
            .map(|n| n.position.0 + node_size_for_ports(n, n.args.len(), n.outputs.len()).0 * 0.5)
            .sum();
        sum / nodes.len() as f32
    };
    let max_bottom = |nodes: &[&PatchNode]| -> f32 {
        nodes
            .iter()
            .map(|n| n.position.1 + node_size_for_ports(n, n.args.len(), n.outputs.len()).1)
            .fold(0.0_f32, f32::max)
    };
    let min_top = |nodes: &[&PatchNode]| -> f32 {
        nodes
            .iter()
            .map(|n| n.position.1)
            .fold(f32::INFINITY, f32::min)
    };
    let max_right = |nodes: &[&PatchNode]| -> f32 {
        nodes
            .iter()
            .map(|n| n.position.0 + node_size_for_ports(n, n.args.len(), n.outputs.len()).0)
            .fold(0.0_f32, f32::max)
    };

    match (!upstream.is_empty(), !downstream.is_empty()) {
        (true, true) => {
            let up_bottom = max_bottom(upstream);
            let down_top = min_top(downstream);
            let vertical_gap = down_top - up_bottom;
            if vertical_gap >= sub_size.1 + 2.5 {
                let cx = (center_x(upstream) + center_x(downstream)) * 0.5;
                let mid_y = (up_bottom + down_top) * 0.5;
                ((cx - sub_size.0 * 0.5).max(2.0), (mid_y - sub_size.1 * 0.5).max(2.0))
            } else {
                // Tight vertical splice: sit neatly to the side at the splice
                // band (below upstream, clear of the downstream column) so the
                // return cable routes around cleanly instead of shooting back
                // up through downstream boxes.
                let side_x = max_right(upstream).max(max_right(downstream)) + 3.0;
                (side_x.max(2.0), (up_bottom + 2.0).max(2.0))
            }
        }
        (true, false) => {
            let cx = center_x(upstream);
            (
                (cx - sub_size.0 * 0.5).max(2.0),
                max_bottom(upstream) + ANCHOR_VERTICAL_GAP,
            )
        }
        (false, true) => {
            let cx = center_x(downstream);
            (
                (cx - sub_size.0 * 0.5).max(2.0),
                (min_top(downstream) - sub_size.1 - ANCHOR_VERTICAL_GAP).max(2.0),
            )
        }
        (false, false) => {
            let max_x = obstacles
                .iter()
                .map(|r| r.x + r.w)
                .fold(0.0_f32, f32::max);
            if max_x > 0.0 {
                (max_x + 4.0, 4.0)
            } else {
                (4.0, 4.0)
            }
        }
    }
}

fn loose_macro_anchor(visible: &Patch, interaction: &PatcherInteractionState) -> (f32, f32) {
    // Prefer placing near the user's selected box if one is selected.
    if let Some(selected_id) = interaction.selected_nodes.iter().next()
        && let Some(node) = visible.nodes.iter().find(|n| &n.id == selected_id)
    {
        return ((node.position.0 - 18.0).max(2.0), node.position.1.max(2.0));
    }
    let non_param: Vec<&PatchNode> = visible
        .nodes
        .iter()
        .filter(|n| !matches!(n.kind, NodeKind::Param | NodeKind::Comment | NodeKind::MacroDefinition))
        .collect();
    if non_param.is_empty() {
        return (6.0, 6.0);
    }
    let min_x = non_param
        .iter()
        .map(|n| n.position.0)
        .fold(f32::INFINITY, f32::min);
    let avg_y = non_param.iter().map(|n| n.position.1).sum::<f32>() / non_param.len() as f32;
    ((min_x - 20.0).max(2.0), avg_y.max(4.0))
}

fn group_fits(
    origin: (f32, f32),
    rel_rects: &[(String, Rect)],
    obstacles: &[Rect],
    margin: (f32, f32),
) -> bool {
    if origin.0 < 1.0 || origin.1 < 1.0 {
        return false;
    }
    for (_, rel) in rel_rects {
        let candidate = Rect {
            x: origin.0 + rel.x,
            y: origin.1 + rel.y,
            w: rel.w,
            h: rel.h,
        };
        if obstacles
            .iter()
            .any(|obs| candidate.intersects_with_margin(obs, margin.0, margin.1))
        {
            return false;
        }
    }
    true
}

fn find_collision_free_group_origin(
    ideal: (f32, f32),
    rel_rects: &[(String, Rect)],
    obstacles: &[Rect],
    margin: (f32, f32),
    avoid_below: Option<Rect>,
) -> (f32, f32) {
    let penalty = |origin: (f32, f32)| -> f32 {
        let Some(down) = avoid_below else {
            return 0.0;
        };
        let sits_under_downstream = rel_rects.iter().any(|(_, rel)| {
            let left = origin.0 + rel.x;
            let right = left + rel.w;
            let top = origin.1 + rel.y;
            top >= down.y && right > down.x - 1.5 && left < down.x + down.w + 1.5
        });
        if sits_under_downstream { 2500.0 } else { 0.0 }
    };

    if group_fits(ideal, rel_rects, obstacles, margin) && penalty(ideal) == 0.0 {
        return ideal;
    }
    // Search concentric rings around `ideal`, weighting vertical displacement
    // heavier than horizontal so side-spliced subgraphs stay aligned with the
    // splice band rather than jumping far above/below or sitting directly under
    // downstream boxes.
    let step = 2.0_f32;
    let mut best: Option<((f32, f32), f32)> = None;
    for ring in 1..=25 {
        let r = ring as f32 * step;
        for step_idx in -ring..=ring {
            let offset = step_idx as f32 * step;
            let ring_candidates = [
                (ideal.0 + r, ideal.1 + offset),
                (ideal.0 - r, ideal.1 + offset),
                (ideal.0 + offset, ideal.1 - r),
                (ideal.0 + offset, ideal.1 + r),
            ];
            for cand in ring_candidates {
                if !group_fits(cand, rel_rects, obstacles, margin) {
                    continue;
                }
                let dx = cand.0 - ideal.0;
                let dy = (cand.1 - ideal.1) * 1.4;
                let score = dx * dx + dy * dy + penalty(cand);
                if best.is_none_or(|(_, best_score)| score < best_score) {
                    best = Some((cand, score));
                }
            }
        }
        // Only short-circuit early when we found a clean non-penalized slot.
        if let Some((pos, score)) = best
            && score < 2000.0
        {
            return pos;
        }
    }
    if let Some((pos, _)) = best {
        return pos;
    }
    // Guaranteed fallback: to the right of all existing boxes.
    let max_x = obstacles
        .iter()
        .map(|r| r.x + r.w)
        .fold(0.0_f32, f32::max);
    (max_x + 4.0, ideal.1.max(2.0))
}

fn find_collision_free_point(
    ideal: (f32, f32),
    size: (f32, f32),
    obstacles: &[Rect],
) -> (f32, f32) {
    find_collision_free_point_with_margin(
        ideal,
        size,
        obstacles,
        (OBSTACLE_MARGIN_X, OBSTACLE_MARGIN_Y),
    )
}

fn find_collision_free_point_with_margin(
    ideal: (f32, f32),
    size: (f32, f32),
    obstacles: &[Rect],
    margin: (f32, f32),
) -> (f32, f32) {
    let single = [(String::new(), Rect::from_pos_size((0.0, 0.0), size))];
    find_collision_free_group_origin(ideal, &single, obstacles, margin, None)
}

/// Detect any cycle among `ConnectionKind::Forward` edges (history feedback
/// edges are `ConnectionKind::Feedback` and are legal).
fn find_forward_cycle(patch: &Patch) -> Option<Vec<String>> {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for conn in &patch.connections {
        if conn.kind == ConnectionKind::Feedback {
            continue;
        }
        adj.entry(conn.from_node.as_str())
            .or_default()
            .push(conn.to_node.as_str());
    }
    let mut state: HashMap<&str, u8> = HashMap::new(); // 0=unvisited, 1=visiting, 2=done
    let mut stack: Vec<&str> = Vec::new();
    for &node in adj.keys() {
        if state.get(node).copied().unwrap_or(0) != 0 {
            continue;
        }
        if let Some(cycle) = dfs_cycle(node, &adj, &mut state, &mut stack) {
            return Some(cycle);
        }
    }
    None
}

fn dfs_cycle<'a>(
    node: &'a str,
    adj: &BTreeMap<&'a str, Vec<&'a str>>,
    state: &mut HashMap<&'a str, u8>,
    stack: &mut Vec<&'a str>,
) -> Option<Vec<String>> {
    state.insert(node, 1);
    stack.push(node);
    if let Some(neighbors) = adj.get(node) {
        for &next in neighbors {
            match state.get(next).copied().unwrap_or(0) {
                1 => {
                    let start = stack.iter().position(|&n| n == next).unwrap_or(0);
                    let mut cycle: Vec<String> =
                        stack[start..].iter().map(|s| (*s).to_string()).collect();
                    cycle.push(next.to_string());
                    return Some(cycle);
                }
                0 => {
                    if let Some(cycle) = dfs_cycle(next, adj, state, stack) {
                        return Some(cycle);
                    }
                }
                _ => {}
            }
        }
    }
    stack.pop();
    state.insert(node, 2);
    None
}

fn format_edit_summary(report: &AgentPatchEditReport) -> String {
    let mut parts = Vec::new();
    if !report.added_macros.is_empty() {
        parts.push(format!("added macro(s) {}", report.added_macros.join(", ")));
    }
    if !report.updated_macros.is_empty() {
        parts.push(format!(
            "updated macro(s) {}",
            report.updated_macros.join(", ")
        ));
    }
    if !report.loose_macro_instances.is_empty() {
        let placed = report
            .loose_macro_instances
            .iter()
            .map(|(m, id)| format!("`{m}` (box {id})"))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("placed unwired macro box(es): {placed}"));
    }
    if !report.added_nodes.is_empty() {
        parts.push(format!(
            "added {} box(es) ({})",
            report.added_nodes.len(),
            report.added_nodes.join(", ")
        ));
    }
    if !report.updated_nodes.is_empty() {
        parts.push(format!(
            "updated {} box(es) in-place ({})",
            report.updated_nodes.len(),
            report.updated_nodes.join(", ")
        ));
    }
    if !report.removed_nodes.is_empty() {
        parts.push(format!(
            "removed {} box(es) ({})",
            report.removed_nodes.len(),
            report.removed_nodes.join(", ")
        ));
    }
    if parts.is_empty() {
        "Patch updated (unsaved; Cmd+Z undoes it).".to_string()
    } else {
        let joined = parts.join("; ");
        let mut chars = joined.chars();
        let cap = match chars.next() {
            Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
            None => joined,
        };
        format!("{cap} (unsaved; Cmd+Z undoes it).")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget_render::patcher::parse_patch_source;

    const SYNTH_BASE: &str = r#"
(param attack @default 10 @min 1 @max 2000 @unit ms)
(param decay @default 120 @min 1 @max 2000 @unit ms)
(param sustain @default 0.8 @min 0 @max 1)
(param release @default 180 @min 1 @max 5000 @unit ms)
(param gain @default 0.5 @min 0 @max 1 @mod true @mod-mode additive)
(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def trigger (in 5 @name trigger))
(defmacro cross-fm-2op (f1 f2 idx1 idx2)
  (def a (sin (* (phasor f1) 6.2831853)))
  (def b (sin (* (phasor f2) 6.2831853)))
  (tuple (* a idx1) (* b idx2)))
(def (out-1 out-2) (cross-fm-2op pitch (* pitch 1.5) 0.1 0.2))
(def adsr-1 (adsr gate trigger attack decay sustain release))
(def mul-1 (* (+ out-1 out-2) adsr-1 (mod gain)))
(out mul-1 1 @name audio)
"#;

    #[test]
    fn read_live_patch_shows_canonical_dgenlisp_and_multi_output_ids() {
        let mut base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        super::super::collapse_inline_sums(&mut base);
        let state = PatcherInteractionState::default();
        let visible = sidecar::root_patch_with_interaction(&base, &state);
        let text = format_live_patch_for_agent(
            Path::new("/tmp/synth/dsp.lisp"),
            PatcherIntent::Instrument,
            &visible,
            &state,
        )
        .unwrap();
        assert!(text.contains("(defmacro cross-fm-2op"), "got:\n{text}");
        assert!(text.contains("(def (out-1 out-2)"), "got:\n{text}");
        assert!(text.contains("(def mul-1"), "got:\n{text}");
        assert!(text.contains("Multi-output boxes"), "got:\n{text}");
    }

    #[test]
    fn splice_filter_and_envelope_preserves_existing_positions_and_cables() {
        let mut base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        super::super::collapse_inline_sums(&mut base);
        let state = PatcherInteractionState::default();
        let before_positions: HashMap<String, (f32, f32)> = base
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.position))
            .collect();

        let forms = r#"
(param cutoff @default 1200 @min 40 @max 12000 @mod true)
(param res @default 0.7 @min 0.5 @max 10)
(param fenv_amt @default 2000 @min 0 @max 8000)
(def fenv (adsr gate trigger 5 250 0.2 300))
(def fcut (clip (+ (* fenv fenv_amt) (mod cutoff)) 40 16000))
(def filt (svf (+ out-1 out-2) fcut res 0))
(def mul-1 (* filt adsr-1 (mod gain)))
"#;

        let (next, report) = apply_patch_edit_to_state(
            &base,
            PatcherIntent::Instrument,
            &state,
            forms,
            &[],
        )
        .unwrap();

        assert!(report.added_nodes.contains(&"cutoff".to_string()));
        assert!(report.added_nodes.contains(&"res".to_string()));
        assert!(report.added_nodes.contains(&"fenv_amt".to_string()));
        assert!(report.added_nodes.contains(&"fenv".to_string()));
        assert!(report.added_nodes.contains(&"fcut".to_string()));
        assert!(report.added_nodes.contains(&"filt".to_string()));
        assert_eq!(report.updated_nodes, vec!["mul-1".to_string()]);

        let visible = sidecar::root_patch_with_interaction(&base, &next);
        // Every existing box kept its exact position.
        for (id, pos) in &before_positions {
            if let Some(node) = visible.nodes.iter().find(|n| &n.id == id) {
                assert_eq!(node.position, *pos, "existing node {id} should not move");
            }
        }
        // Generated DGenLisp routes both cross-fm-2op outlets through filt into mul-1.
        let generated = generate::generate_patch_source(&visible, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(generated.contains("(param cutoff "), "got:\n{generated}");
        assert!(generated.contains("(def fenv (adsr gate trigger 5 250 0.2 300))"), "got:\n{generated}");
        assert!(
            generated.contains("(def filt (svf (+ out-1 out-2) fcut res 0))"),
            "got:\n{generated}"
        );
        assert!(
            generated.contains("(def mul-1 (* filt adsr-1 (mod gain)))"),
            "got:\n{generated}"
        );
        assert!(generated.contains("(out mul-1 1"), "got:\n{generated}");

        // No newly placed visible node overlaps any other visible node.
        let hidden = hidden_inline_node_ids(&visible);
        let input_indices = patch_input_indices(&visible);
        let in_counts = patch_input_slot_counts(&visible, &input_indices);
        let out_counts = patch_output_counts(&visible);
        let new_set: HashSet<&str> = report.added_nodes.iter().map(String::as_str).collect();
        let rects: Vec<(&str, Rect)> = visible
            .nodes
            .iter()
            .filter(|n| !hidden.contains(&n.id) && n.kind != NodeKind::MacroDefinition)
            .map(|n| {
                let sz = node_size_for_ports(
                    n,
                    in_counts.get(&n.id).copied().unwrap_or(0),
                    out_counts.get(&n.id).copied().unwrap_or(0),
                );
                (n.id.as_str(), Rect::from_pos_size(n.position, sz))
            })
            .collect();
        for &(a_id, a_rect) in &rects {
            if !new_set.contains(a_id) {
                continue;
            }
            for &(b_id, b_rect) in &rects {
                if a_id == b_id {
                    continue;
                }
                assert!(
                    !a_rect.intersects_with_margin(&b_rect, 0.0, 0.0),
                    "new node {a_id} ({a_rect:?}) overlaps {b_id} ({b_rect:?})"
                );
            }
        }
    }

    #[test]
    fn new_defmacro_without_call_drops_loose_instance_box_and_can_be_edited_in_place() {
        let base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        let state = PatcherInteractionState::default();

        // 1) Drop two new defmacros in one shot without wiring them (Cmd+K bubble workflow).
        let create_forms = r#"
(defmacro fold-drive (sig amt)
  (sin (* sig amt)))
(defmacro soft-sat (sig drive)
  (tanh (* sig drive)))
"#;
        let (state1, report1) = apply_patch_edit_to_state(
            &base,
            PatcherIntent::Instrument,
            &state,
            create_forms,
            &[],
        )
        .unwrap();
        assert_eq!(report1.added_macros, vec!["fold-drive", "soft-sat"]);
        assert_eq!(report1.loose_macro_instances.len(), 2);

        // `read_live_patch_for_agent` exposes the loose boxes under Unwired boxes!
        let visible1 = sidecar::root_patch_with_interaction(&base, &state1);
        let read_out = format_live_patch_for_agent(
            Path::new("/tmp/synth/dsp.lisp"),
            PatcherIntent::Instrument,
            &visible1,
            &state1,
        )
        .unwrap();
        assert!(read_out.contains("(defmacro fold-drive"), "got:\n{read_out}");
        assert!(read_out.contains("(defmacro soft-sat"), "got:\n{read_out}");
        assert!(read_out.contains("Unwired boxes on canvas"), "got:\n{read_out}");
        assert!(read_out.contains("fold-drive"), "got:\n{read_out}");

        // 2) Edit an existing macro in-place — purely in-memory, no extra loose box!
        let edit_macro = r#"
(defmacro fold-drive (sig amt)
  (sin (* (tanh sig) amt)))
"#;
        let (state2, report2) = apply_patch_edit_to_state(
            &base,
            PatcherIntent::Instrument,
            &state1,
            edit_macro,
            &[],
        )
        .unwrap();
        assert_eq!(report2.updated_macros, vec!["fold-drive"]);
        assert!(report2.loose_macro_instances.is_empty());

        let visible2 = sidecar::root_patch_with_interaction(&base, &state2);
        let gen2 = generate::generate_patch_source(&visible2, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(gen2.contains("(tanh sig)"), "got:\n{gen2}");
    }

    #[test]
    fn rejects_unprojectable_code_and_cycles_without_mutating() {
        let base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        let state = PatcherInteractionState::default();

        let bad_let = "(def bad (let ((x 1)) (+ x 2)))";
        let err = apply_patch_edit_to_state(&base, PatcherIntent::Instrument, &state, bad_let, &[])
            .unwrap_err();
        assert!(err.contains("cannot draw"), "got: {err}");

        let bad_cycle = "(def mul-1 (* mul-1 0.5))";
        let err =
            apply_patch_edit_to_state(&base, PatcherIntent::Instrument, &state, bad_cycle, &[])
                .unwrap_err();
        assert!(err.contains("cycle"), "got: {err}");
    }

    #[test]
    fn out_rewiring_history_and_removal_work_cleanly() {
        let base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        let state = PatcherInteractionState::default();

        let forms = r#"
(make-history fb)
(def wet (mix mul-1 (read-history fb) 0.35))
(write-history fb (* wet 0.7))
(out wet 1)
"#;
        let (state1, report1) = apply_patch_edit_to_state(
            &base,
            PatcherIntent::Instrument,
            &state,
            forms,
            &[],
        )
        .unwrap();
        assert!(report1.added_nodes.contains(&"fb".to_string()));
        assert!(report1.added_nodes.contains(&"wet".to_string()));
        assert!(report1.updated_nodes.contains(&"audio".to_string()));

        let visible1 = sidecar::root_patch_with_interaction(&base, &state1);
        let gen1 = generate::generate_patch_source(&visible1, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(gen1.contains("(make-history fb)"), "got:\n{gen1}");
        assert!(gen1.contains("(write-history fb "), "got:\n{gen1}");
        assert!(gen1.contains("(out wet 1 @name audio)"), "got:\n{gen1}");

        // Now bypass wet back to mul-1 and remove wet + fb.
        let (state2, report2) = apply_patch_edit_to_state(
            &base,
            PatcherIntent::Instrument,
            &state1,
            "(out mul-1 1)",
            &["wet".to_string(), "fb".to_string()],
        )
        .unwrap();
        assert_eq!(report2.removed_nodes.len(), 2);
        let visible2 = sidecar::root_patch_with_interaction(&base, &state2);
        let gen2 = generate::generate_patch_source(&visible2, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(!gen2.contains("make-history fb"), "got:\n{gen2}");
        assert!(gen2.contains("(out mul-1 1 @name audio)"), "got:\n{gen2}");
    }

    #[test]
    fn preserves_comments_updates_params_in_place_and_undoes_in_one_step() {
        let mut base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        super::super::collapse_inline_sums(&mut base);
        base.nodes.push(PatchNode {
            id: "note-1".to_string(),
            op: "comment".to_string(),
            kind: NodeKind::Comment,
            label: "; keep this comment intact".to_string(),
            args: Vec::new(),
            outputs: Vec::new(),
            position: (40.0, 12.0),
            width: None,
            height: None,
            param: None,
            inline_inputs: Vec::new(),
            synthesized: false,
            diagnostic: None,
            source: None,
        });

        let key = 0xA6E4_7ED1_u64;
        state::set_patcher_interaction_state_without_history(
            key,
            PatcherInteractionState::default(),
        );

        let before = state::get_patcher_interaction_state(key);
        let gain_pos = base
            .nodes
            .iter()
            .find(|n| n.id == "gain")
            .unwrap()
            .position;

        // Update existing param `gain` in-place + add a new defmacro + splice it.
        let forms = r#"
(param gain @default 0.75 @min 0 @max 1 @mod true @mod-mode additive)
(defmacro warm-drive (x)
  (tanh (* x 2.0)))
(def driven (warm-drive mul-1))
(out driven 1)
"#;
        let (after, report) =
            apply_patch_edit_to_state(&base, PatcherIntent::Instrument, &before, forms, &[])
                .unwrap();
        assert!(report.updated_nodes.contains(&"gain".to_string()));
        assert!(report.added_macros.contains(&"warm-drive".to_string()));
        assert!(report.loose_macro_instances.is_empty(), "instantiated in forms");

        // Commit through `set_patcher_interaction_state` so history records one undo step.
        state::set_patcher_interaction_state(key, after.clone());
        let visible_after = sidecar::root_patch_with_interaction(&base, &after);

        // Comment box survived untouched at its exact position, and read_patch lists it.
        let comment = visible_after
            .nodes
            .iter()
            .find(|n| n.id == "note-1")
            .expect("comment box must survive");
        assert_eq!(comment.position, (40.0, 12.0));
        let read_text = format_live_patch_for_agent(
            Path::new("/tmp/synth/dsp.lisp"),
            PatcherIntent::Instrument,
            &visible_after,
            &after,
        )
        .unwrap();
        assert!(read_text.contains("keep this comment intact"), "got:\n{read_text}");

        // `gain` was updated in-place without duplicating or moving.
        let gain_nodes: Vec<&PatchNode> = visible_after
            .nodes
            .iter()
            .filter(|n| n.param.as_ref().is_some_and(|p| p.name == "gain"))
            .collect();
        assert_eq!(gain_nodes.len(), 1);
        assert_eq!(gain_nodes[0].position, gain_pos);
        assert!(gain_nodes[0].label.contains("@default 0.75"));

        // Single Cmd+Z undoes the entire edit (param + macro + driven + out)!
        let mut undone = state::get_patcher_interaction_state(key);
        assert!(state::apply_patcher_history_step(key, &mut undone, false));
        let visible_undone = sidecar::root_patch_with_interaction(&base, &undone);
        let gen_undone = generate::generate_patch_source(&visible_undone, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(!gen_undone.contains("warm-drive"), "got:\n{gen_undone}");
        assert!(!gen_undone.contains("driven"), "got:\n{gen_undone}");
        assert!(gen_undone.contains("(out mul-1 1 @name audio)"), "got:\n{gen_undone}");
        assert!(gen_undone.contains("@default 0.5"), "got:\n{gen_undone}");

        // Single Cmd+Shift+Z redoes it cleanly!
        assert!(state::apply_patcher_history_step(key, &mut undone, true));
        let visible_redone = sidecar::root_patch_with_interaction(&base, &undone);
        let gen_redone = generate::generate_patch_source(&visible_redone, PatcherIntent::Instrument)
            .unwrap()
            .source;
        assert!(gen_redone.contains("(defmacro warm-drive"), "got:\n{gen_redone}");
        assert!(gen_redone.contains("(out driven 1 @name audio)"), "got:\n{gen_redone}");
        assert!(gen_redone.contains("@default 0.75"), "got:\n{gen_redone}");
    }

    #[test]
    fn inlines_slot_constants_stacks_params_tightly_routes_segmented_cables_and_updates_created_nodes()
    {
        let mut base = parse_patch_source(SYNTH_BASE, PatcherIntent::Instrument).unwrap();
        super::super::collapse_inline_sums(&mut base);
        let state0 = PatcherInteractionState::default();

        // 1) Add params, an adsr with inline literals `1` and `0` before `pd_decay`,
        //    and a defmacro whose body has `(* u twopi res)`.
        let forms1 = r#"
(param pd @default 0.6 @min 0 @max 1 @mod true)
(param pd_env @default 0.3 @min -1 @max 1)
(param pd_decay @default 300 @min 1 @max 3000 @unit ms)
(defmacro cz-warp (u pd_amt res)
  (def osc (cos (* u twopi res)))
  (* osc (+ 0.5 (* pd_amt 0.5))))
(def pd-env (adsr gate trigger 1 pd_decay 0 pd_decay))
(def pd-amt (clip (+ (* pd-env pd_env) (mod pd)) 0 1))
(def warped (cz-warp (phasor pitch) pd-amt 2))
(def mul-1 (* warped adsr-1 (mod gain)))
"#;
        let (state1, report1) =
            apply_patch_edit_to_state(&base, PatcherIntent::Instrument, &state0, forms1, &[])
                .unwrap();
        let visible1 = sidecar::root_patch_with_interaction(&base, &state1);

        // Zero stray `1` or `0` constant boxes for `adsr gate trigger 1 pd_decay 0 pd_decay`!
        let stray_adsr_consts: Vec<&PatchNode> = visible1
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Constant && matches!(n.op.as_str(), "0" | "1"))
            .collect();
        assert!(
            stray_adsr_consts.is_empty(),
            "slot >= 1 literals should stay inline, got: {stray_adsr_consts:?}"
        );
        let pd_env_node = visible1
            .nodes
            .iter()
            .find(|n| n.id == "pd-env")
            .expect("pd-env node");
        assert_eq!(pd_env_node.label, "adsr ? 1 pd_decay 0 pd_decay");

        // Inside the `cz-warp` macro, `twopi` in `(* u twopi res)` is inlined too (no stray twopi box).
        let cz_macro = visible1
            .macros
            .iter()
            .find(|m| m.name == "cz-warp")
            .expect("cz-warp macro");
        assert!(
            !cz_macro
                .patch
                .nodes
                .iter()
                .any(|n| n.kind == NodeKind::Constant && n.op == "twopi"),
            "twopi in slot 1 inside macro should stay inline: {:?}",
            cz_macro.patch.nodes
        );

        // New params stack tightly at PARAM_STACK_VERTICAL_GAP (1.1), not 3+ cells apart.
        let pd_node = visible1.nodes.iter().find(|n| n.id == "pd").unwrap();
        let pd_env_param = visible1.nodes.iter().find(|n| n.id == "pd_env").unwrap();
        let pd_height = node_size_for_ports(pd_node, 0, 1).1;
        let gap = pd_env_param.position.1 - (pd_node.position.1 + pd_height);
        assert!(
            (gap - layout::PARAM_STACK_VERTICAL_GAP).abs() < 0.05,
            "expected tight param gap {}, got {gap}",
            layout::PARAM_STACK_VERTICAL_GAP
        );

        // Every newly created visible cable gets orthogonal segmented routing.
        let created_cables: Vec<_> = state1
            .edit_state
            .connections
            .values()
            .filter(|e| matches!(e.origin, PatcherConnectionOrigin::Created { .. }))
            .collect();
        assert!(!created_cables.is_empty());
        for cable in &created_cables {
            assert!(
                cable.segment.is_some_and(|s| s.is_segmented),
                "created cable {:?} -> {:?} should have orthogonal segment routing",
                cable.from,
                cable.to
            );
        }

        // 2) Re-defining a session-created node (`warped`) with a DIFFERENT operator
        //    updates its box text in-place instead of leaving the old operator behind.
        assert!(report1.added_nodes.contains(&"warped".to_string()));
        let forms2 = "(def warped (svf (phasor pitch) 800 0.7 0))";
        let (state2, report2) =
            apply_patch_edit_to_state(&base, PatcherIntent::Instrument, &state1, forms2, &[])
                .unwrap();
        assert_eq!(report2.updated_nodes, vec!["warped".to_string()]);
        let visible2 = sidecar::root_patch_with_interaction(&base, &state2);
        let warped2 = visible2.nodes.iter().find(|n| n.id == "warped").unwrap();
        assert_eq!(warped2.op, "svf", "expected updated op svf, got {:?}", warped2.label);
    }
}
