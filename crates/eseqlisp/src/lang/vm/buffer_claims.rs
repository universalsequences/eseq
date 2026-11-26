//! Who draws a named buffer when more than one module's `effect-buffer`
//! names it.
//!
//! The first module to define a buffer's view is its *original*. A later
//! `(effect-buffer "*mixer*" …)` from another module (an experiment in an
//! untitled file, a package's reskin) is a further *claim*: the newest claim
//! whose module's overrides are switched on draws, and every other claim is
//! *parked*: its effects are retargeted at a name no buffer has, so they
//! neither draw nor run until the buffer comes back to them.
//!
//! A module holds one claim per buffer; evaluating it again replaces its own
//! claim in place. `(restore-buffer name)` drops every claim but the
//! original; switching a module's overrides off (Customize, a detach, an
//! untitled file closing) parks its claims without dropping them, and
//! `(toggle-buffer name)` flips one buffer between its original and what
//! replaced it, for a key.
//!
//! Effects of one module that name the same buffer more than once, bound
//! view buffers (`view_buffers.rs`) and headerless sources (all one implicit
//! module) are outside this: they share a buffer as they always have.

use super::{EffectTarget, NodeId, PendingUiUpdate, ReactiveNode, VM, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// One module's `effect-buffer` on a buffer name.
#[derive(Clone, Debug, PartialEq)]
pub struct BufferClaim {
    pub module: String,
    /// Its top-level effect.
    pub node_id: NodeId,
}

/// A buffer name's claims, oldest first: the first is its original.
#[derive(Clone, Debug, Default)]
pub struct BufferClaims {
    claims: Vec<BufferClaim>,
    /// The claim's effect whose family targets the buffer now.
    drawer: Option<NodeId>,
    /// Toggled to its original view while later claims stand.
    shows_original: bool,
}

/// Parked effects target names that start with this: no buffer has one.
const PARKED_PREFIX: char = '\u{1}';
/// The module slot of a dropped claim's parked effects: nothing unparks it.
const DROPPED: &str = "\u{1}dropped";

fn parked_name(buffer: &str, module: &str) -> String {
    format!("{PARKED_PREFIX}parked:{module}:{buffer}")
}

/// Whether `target` is where parked effects point: an update for it has no
/// buffer to go to.
pub fn is_parked_target(target: &EffectTarget) -> bool {
    matches!(target, EffectTarget::BufferName(name) if name.starts_with(PARKED_PREFIX))
}

impl VM {
    /// Record that effect `node_id`, defined by the module being evaluated,
    /// draws `buffer`, and settle who draws it now. Returns the target the
    /// effect runs under: the buffer, or its parked name.
    pub(super) fn claim_buffer(&mut self, node_id: NodeId, buffer: &str) -> EffectTarget {
        let module = self.current_module_name().to_string();
        let mut entry = self.buffer_claims.remove(buffer).unwrap_or_default();
        entry.claims.retain(|claim| claim.node_id == node_id || self.dag.nodes.contains_key(&claim.node_id));
        if !entry.claims.iter().any(|claim| claim.node_id == node_id) {
            match entry.claims.iter_mut().find(|claim| claim.module == module) {
                // The module evaluated again: its claim keeps its place.
                Some(claim) => {
                    if entry.drawer == Some(claim.node_id) {
                        entry.drawer = Some(node_id);
                    }
                    claim.node_id = node_id;
                }
                None => entry.claims.push(BufferClaim { module, node_id }),
            }
        }
        // A view just (re)defined is what its author wants to see.
        if entry.claims.first().is_some_and(|original| original.node_id != node_id) {
            entry.shows_original = false;
        }
        self.buffer_claims.insert(buffer.to_string(), entry);
        self.settle_buffer(buffer, Some(node_id));
        let target = self.effect_target_of(node_id).unwrap_or_else(|| EffectTarget::BufferName(buffer.to_string()));
        target
    }

    fn effect_target_of(&self, node_id: NodeId) -> Option<EffectTarget> {
        match self.dag.nodes.get(&node_id) {
            Some(ReactiveNode::Effect { target, .. }) => Some(target.clone()),
            _ => None,
        }
    }

    /// The newest claim on `buffer` past its original whose module is
    /// switched on: what replaces the original, whether or not it is
    /// toggled away right now.
    fn replacing_claim(&self, buffer: &str) -> Option<&BufferClaim> {
        let claims = &self.buffer_claims.get(buffer)?.claims;
        claims.iter().skip(1).rev().find(|claim| !self.disabled_override_modules.contains(&claim.module))
    }

    /// The claim that should draw `buffer`: what replaces the original,
    /// unless the buffer is toggled to its original or nothing does.
    fn live_claim(&self, buffer: &str) -> Option<BufferClaim> {
        let entry = self.buffer_claims.get(buffer)?;
        self.replacing_claim(buffer)
            .filter(|_| !entry.shows_original)
            .or_else(|| entry.claims.first())
            .cloned()
    }

    /// Flip `buffer` between its original view and what replaced it. True
    /// when the replacement shows afterwards; nil when nothing replaced it.
    pub fn toggle_buffer(&mut self, buffer: &str) -> Option<bool> {
        self.replacing_claim(buffer)?;
        let entry = self.buffer_claims.get_mut(buffer)?;
        entry.shows_original = !entry.shows_original;
        let replaced = !entry.shows_original;
        self.settle_buffer(buffer, None);
        Some(replaced)
    }

    /// Point every effect that targets `from` at `to`.
    fn retarget_effects(&mut self, from: &EffectTarget, to: &EffectTarget, except: Option<NodeId>) {
        for (id, node) in self.dag.nodes.iter_mut() {
            if Some(*id) == except {
                continue;
            }
            if let ReactiveNode::Effect { target, .. } = node
                && target == from
            {
                *target = to.clone();
            }
        }
    }

    /// Make `buffer`'s live claim the one that draws it. `fresh` is an effect
    /// just defined on the buffer (not yet run), which is nobody's family
    /// but its own.
    fn settle_buffer(&mut self, buffer: &str, fresh: Option<NodeId>) {
        let Some(live) = self.live_claim(buffer) else { return };
        let on_buffer = EffectTarget::BufferName(buffer.to_string());
        let Some(entry) = self.buffer_claims.get(buffer) else { return };
        let drawer = entry.drawer;
        let module_of = |node: NodeId| {
            entry.claims.iter().find(|claim| claim.node_id == node).map(|claim| claim.module.clone())
        };
        // A fresh effect that is not to draw waits under its module's name.
        if let Some(fresh) = fresh
            && fresh != live.node_id
            && let Some(module) = module_of(fresh)
            && let Some(ReactiveNode::Effect { target, .. }) = self.dag.nodes.get_mut(&fresh)
        {
            *target = EffectTarget::BufferName(parked_name(buffer, &module));
        }
        if drawer == Some(live.node_id) {
            return;
        }
        // The outgoing family (everything on the buffer but a fresh effect
        // that is about to draw) parks under its module's name.
        if let Some(drawer) = drawer {
            let module = self
                .buffer_claims
                .get(buffer)
                .and_then(|entry| entry.claims.iter().find(|claim| claim.node_id == drawer))
                .map_or_else(|| DROPPED.to_string(), |claim| claim.module.clone());
            let parked = EffectTarget::BufferName(parked_name(buffer, &module));
            self.retarget_effects(&on_buffer, &parked, fresh.filter(|fresh| *fresh == live.node_id));
            self.pending_widget_trees.retain(|pending| *pending.target() != on_buffer);
        }
        // The incoming one comes back from its parked name and draws afresh.
        let parked = EffectTarget::BufferName(parked_name(buffer, &live.module));
        self.retarget_effects(&parked, &on_buffer, None);
        if let Some(ReactiveNode::Effect { target, .. }) = self.dag.nodes.get_mut(&live.node_id) {
            *target = on_buffer;
        }
        self.subtree_render_cache.clear();
        if fresh != Some(live.node_id) {
            self.dag.mark_dirty(live.node_id);
        }
        if let Some(entry) = self.buffer_claims.get_mut(buffer) {
            entry.drawer = Some(live.node_id);
        }
    }

    /// Settle every claimed buffer again: a module was switched on or off.
    pub(super) fn settle_buffer_claims(&mut self) {
        let buffers: Vec<String> = self
            .buffer_claims
            .iter()
            .filter(|(_, entry)| entry.claims.len() > 1)
            .map(|(buffer, _)| buffer.clone())
            .collect();
        for buffer in buffers {
            self.settle_buffer(&buffer, None);
        }
    }

    /// Give `buffer` back to its original view, dropping every later claim.
    /// False when nothing else had claimed it.
    pub fn restore_buffer(&mut self, buffer: &str) -> bool {
        let Some(entry) = self.buffer_claims.get_mut(buffer) else { return false };
        if entry.claims.len() < 2 {
            return false;
        }
        let dropped: Vec<BufferClaim> = entry.claims.drain(1..).collect();
        entry.shows_original = false;
        // What they left parked never comes back.
        for claim in &dropped {
            let parked = EffectTarget::BufferName(parked_name(buffer, &claim.module));
            let gone = EffectTarget::BufferName(parked_name(buffer, DROPPED));
            self.retarget_effects(&parked, &gone, None);
        }
        self.settle_buffer(buffer, None);
        true
    }

    /// The buffers a module other than their original's replaces (shown or
    /// toggled away), with that module, sorted by name.
    pub fn replaced_buffers(&self) -> Vec<(String, String)> {
        let mut replaced: Vec<(String, String)> = self
            .buffer_claims
            .keys()
            .filter_map(|buffer| Some((buffer.clone(), self.replacing_claim(buffer)?.module.clone())))
            .collect();
        replaced.sort();
        replaced
    }

    /// Drop pending updates of parked effects: they have no buffer.
    pub fn drop_parked_updates(updates: &mut Vec<PendingUiUpdate>) {
        updates.retain(|update| !is_parked_target(update.target()));
    }
}

pub(super) fn register_natives(vm: &mut VM) {
    vm.register_native_with_vm("restore-buffer", |args, vm| match args.first() {
        Some(Value::String(buffer)) => Value::Bool(vm.restore_buffer(buffer)),
        _ => {
            super::log_native_misuse("restore-buffer", "expects a buffer name string");
            Value::Nil
        }
    });
    // (toggle-buffer name) -> true when the replacement shows, false when
    // the original does, nil when nothing replaced the buffer
    vm.register_native_with_vm("toggle-buffer", |args, vm| match args.first() {
        Some(Value::String(buffer)) => vm.toggle_buffer(buffer).map_or(Value::Nil, Value::Bool),
        _ => {
            super::log_native_misuse("toggle-buffer", "expects a buffer name string");
            Value::Nil
        }
    });
    // (replaced-buffers) -> ((dict :buffer name :module who-draws-it) ...)
    vm.register_native_with_vm("replaced-buffers", |_args, vm| {
        let cell = |value: String| Rc::new(RefCell::new(Value::String(value)));
        Value::List(
            vm.replaced_buffers()
                .into_iter()
                .map(|(buffer, module)| {
                    Rc::new(RefCell::new(Value::Map(std::collections::HashMap::from([
                        ("buffer".to_string(), cell(buffer)),
                        ("module".to_string(), cell(module)),
                    ]))))
                })
                .collect(),
        )
    });
}
