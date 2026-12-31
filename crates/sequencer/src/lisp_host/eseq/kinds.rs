/*!
Instance kinds (`docs/instance-kinds-spec.md` §3, §5, §8.1).

A package defines **kinds** with `def-kind`; the host owns **instances** of
them. This module holds the Lisp side of that split:

- the `def-kind` native, which the compiler hands the kind name, the
  `:sequencer` body captured as data (exactly like graph-mode
  `def-sequencer`), the `:state` `(field default)` pairs with their defaults
  already evaluated, and the `:view` function;
- the host **kind registry**: one [`KindDefinition`] per kind id, process-wide
  (like the graph owner cells) because the UI runtime and the scheduler
  runtime both evaluate the same modules but only the host publishes;
- kind ids (`<package name>:<kind name>`), resolved from the package whose
  owned namespace contains the defining module;
- the manifest `kinds` check the Packages tab runs on attach.

Importing a module registers its kinds and creates nothing. The instance list
itself lives in the project model (`crate::project::ProjectInstances`); the
app publishes each instance's sequencer with [`instance_published_sequencer`].
*/

use super::super::*;
use crate::graph::GraphManifest;
use eseqlisp::vm::KindField;
pub use eseqlisp::vm::{SCRATCH_KIND_PACKAGE, kind_id, kind_name_of};

pub const DEF_KIND_SIGNATURE: &str = "(def-kind name :sequencer (graph-body ...) | :generator (:resolution r :requires (m ...) :tick body :trigger track-expr) :document ((field default) | (field type :default d) ...) :state ((field default) | (field type :default d) ...) :view f :keymap mode :icon widget :icon-fill color :on-create f :on-tick f :sidebar f :singleton bool :tags (\"tag\" ...)) | (def-kind name :key () | (index) | (parent index) :host ((field type :set f :range (lo hi) :doc \"...\") ...) :state (...))";
pub const DEF_KIND_DOCS: &str = "Define an instance kind. The host owns instances of it: each one publishes the :sequencer graph body (or the :generator tick body, in which `self` reads the instance's document) under its own id, carries its own :document (per pattern, saved, undoable) and :state cells, and renders (view instance) in its own buffer and step tab (whose keymap is the optional :keymap mode; the optional :icon names a defwidget the tab draws in a chip beside the label, and the optional :icon-fill is that chip's color, e.g. '(0.56 0.36 0.96)). A :generator's optional :trigger (e.g. self.trig-source) names a track whose played steps open the instance's gate on their own boundaries, with their length, note offset and velocity; the tick reads it with (gen-gate) (a rack-owned instance names a member of its rack; negative is none). The optional :routes lists where the document stores track routes, as paths from a :document field through map keys and * (every list item), e.g. ((rows * route)): the host shifts those numbers when a track (or, rack-owned, a member) is removed, turning the removed one's to -1. The optional :on-create function runs once with a freshly created instance (not a duplicate, kit load or reopened project) to write document defaults the :sequencer body cannot express. The optional :on-tick function runs as (f instance dt) once per UI frame (dt in seconds) for each awake instance, for animation such as a spring release; returning nil/false sleeps the instance until (instance-tick-wake instance), and a new instance starts awake. The optional :sidebar function, like :view, renders the instance into a second buffer that the rail column shows in place of the browser while the instance's tab is up (the rail's sidebar toggle brings the browser back). :singleton true allows one instance per project: creating another opens the existing one. The optional :tags lists string tags for filtering in the Packages browser (e.g. '(\"sequencer\" \"p-lock\")). Returns the kind id \"<package>:<name>\". A field's type is inferred from its default or declared as (field type :default d): :number :int :bool :rgb :point :string :any, a kind name, or (list-of type); writes of another type are errors. With :key () the kind is a singleton: def-kind creates its one instance and binds the kind's name to it. With :key (index) the host registers the instances by key and the kind's name is bound to the constructor (name i), which answers the instance under key i or nil; with :key (parent index) they are reached through the parent. Kinds with a :key take only :host fields (typed, pushed by the host; (set! x.field v) calls the field's :set function, and without one the field is read-only) and :state fields, and are never project instances.";
pub const DEF_KIND_KEYWORDS: &[&str] = &[
    "key",
    "host",
    "sequencer",
    "generator",
    "document",
    "state",
    "view",
    "keymap",
    "icon",
    "icon-fill",
    "on-create",
    "on-tick",
    "sidebar",
    "singleton",
    "routes",
    "tags",
];

/// One registered kind, as the host sees it. Everything here is `Send`; the
/// `:view` closure and the evaluated `:state` defaults live in the defining
/// VM's instance-kind schema instead.
#[derive(Clone, Debug, PartialEq)]
pub struct KindDefinition {
    /// `<package name>:<kind name>` (spec §5).
    pub id: String,
    /// The authored kind name (`neural`), used for default labels.
    pub name: String,
    /// The package whose module defined the kind, if any.
    pub package: Option<String>,
    /// The module whose `def-kind` registered the kind (`None` = scratch).
    pub module: Option<String>,
    /// The `:sequencer` resource slot as a parsed graph manifest template.
    /// Each instance publishes a copy with its own id, name and owner.
    pub sequencer: Option<GraphManifest>,
    /// The `:generator` resource slot (docs/jaki-kind-spec.md §4): a
    /// tick-mode template whose `tick_source` is the kind's raw tick body.
    /// Each instance publishes it wrapped so `self` is its document.
    pub generator: Option<PublishedSequencer>,
    /// Declared `:document` fields with their defaults, in order
    /// (docs/jaki-kind-spec.md §3). Values live in the scene-slot store.
    pub document: Vec<(String, crate::process::ProcessLiteral)>,
    /// Declared `:state` field names, in order.
    pub state_fields: Vec<String>,
    pub has_view: bool,
    /// `:keymap`: the mode every instance's view buffer gets (spec §7).
    pub keymap: Option<String>,
    /// `:routes`: where the document stores track routes, as paths — the
    /// document field, then map keys and `*` (every list item); e.g.
    /// `(rows * route)`. A route is a track index (project-owned) or a member
    /// position (rack-owned), negative for none. The host shifts them when a
    /// track or member is removed, as it does a graph's routes (eseq-ssd6
    /// follow-up), and turns those that named it off (-1).
    pub routes: Vec<Vec<String>>,
    /// `:tags`: normalized tags declared on the kind for browser filtering.
    pub tags: Vec<String>,
}

struct KindRegistry {
    kinds: BTreeMap<String, KindDefinition>,
    version: u64,
}

static KIND_REGISTRY: Mutex<KindRegistry> = Mutex::new(KindRegistry {
    kinds: BTreeMap::new(),
    version: 0,
});

fn with_registry<T>(body: impl FnOnce(&mut KindRegistry) -> T) -> T {
    let mut registry = KIND_REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
    body(&mut registry)
}

/// Bumped whenever a kind is registered or changes; the host re-publishes
/// the instances of changed kinds when it moves.
pub fn kind_registry_version() -> u64 {
    with_registry(|registry| registry.version)
}

/// Insert or replace a kind. Returns whether anything changed (an identical
/// re-registration, e.g. the scheduler runtime evaluating the same module,
/// leaves the version alone).
pub fn register_kind(definition: KindDefinition) -> bool {
    with_registry(|registry| {
        if registry.kinds.get(&definition.id) == Some(&definition) {
            return false;
        }
        registry.kinds.insert(definition.id.clone(), definition);
        registry.version += 1;
        true
    })
}

pub fn registered_kind(id: &str) -> Option<KindDefinition> {
    with_registry(|registry| registry.kinds.get(id).cloned())
}

/// [`registered_kind`]`.is_some()` without cloning the definition (and its
/// parsed graph template): for per-frame checks.
pub fn kind_is_registered(id: &str) -> bool {
    with_registry(|registry| registry.kinds.contains_key(id))
}

pub fn registered_kinds() -> Vec<KindDefinition> {
    with_registry(|registry| registry.kinds.values().cloned().collect())
}

/// The kinds a module's `def-kind`s registered.
pub fn kinds_defined_in_module(module: &str) -> Vec<KindDefinition> {
    with_registry(|registry| {
        registry
            .kinds
            .values()
            .filter(|kind| kind.module.as_deref() == Some(module))
            .cloned()
            .collect()
    })
}

/// Forget the kinds `module` registered (an attach the manifest check
/// refused). Returns how many were removed.
pub fn unregister_module_kinds(module: &str) -> usize {
    with_registry(|registry| {
        let before = registry.kinds.len();
        registry.kinds.retain(|_, kind| kind.module.as_deref() != Some(module));
        let removed = before - registry.kinds.len();
        if removed > 0 {
            registry.version += 1;
        }
        removed
    })
}

/// Forget every registered kind. Tests only: the registry is process-wide.
pub fn clear_kind_registry() {
    with_registry(|registry| {
        registry.kinds.clear();
        registry.version += 1;
    });
}

/// The installed package (`author/name`) whose owned namespace holds `module`.
pub fn package_name_for_module(module: &str) -> Option<String> {
    crate::app_paths::app_paths()
        .package_catalog()
        .package_for_module(module)
        .map(|package| package.manifest.name.clone())
}

/// One kind a module declares in its installed package's manifest, as
/// project migration (spec §10) sees it: no code is evaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredKind {
    /// `<package name>:<kind name>`.
    pub id: String,
    /// `PackageKind::legacy_sequencer`: the def-sequencer name the module
    /// published before it declared the kind.
    pub legacy_sequencer: Option<String>,
}

/// The kinds `module`'s installed package declares for that module, in
/// manifest order. Empty when the module is in no installed package or its
/// package declares no kind there.
pub fn declared_kinds_for_module(module: &str) -> Vec<DeclaredKind> {
    crate::app_paths::app_paths()
        .package_catalog()
        .package_for_module(module)
        .map(|package| {
            package
                .manifest
                .kinds
                .iter()
                .filter(|kind| kind.module == module)
                .map(|kind| DeclaredKind {
                    id: package.manifest.kind_id(&kind.name),
                    legacy_sequencer: kind.legacy_sequencer.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The module that defines kind `kind_id` according to its installed
/// package's manifest, or `None` when no installed package declares it
/// (the package is missing: an instance of it stays a placeholder, spec §5).
/// A kit load attaches that module so the kind registers (spec §9).
pub fn declared_module_for_kind(kind_id: &str) -> Option<String> {
    crate::app_paths::app_paths()
        .package_catalog()
        .ordered()
        .find_map(|package| {
            package
                .manifest
                .kinds
                .iter()
                .find(|kind| package.manifest.kind_id(&kind.name) == kind_id)
                .map(|kind| kind.module.clone())
        })
}

/// Heads whose top-level forms give the scheduler something to play or run.
const PLAYING_HEADS: &[&str] =
    &["def-sequencer", "def-process", "def-node", "def-accumulator", "def-midi-fx", "def-song"];

/// The source of `module` in its installed package, read off disk without
/// evaluating it.
fn package_module_source(module: &str) -> Option<String> {
    let catalog = crate::app_paths::app_paths().package_catalog();
    let package = catalog.package_for_module(module)?;
    let relative = module.strip_prefix(package.module_prefix.as_str())?.trim_start_matches('.');
    let root = package.source_root.as_ref()?;
    eseqlisp::modules::module_relative_file_candidates(relative)
        .into_iter()
        .find_map(|candidate| std::fs::read_to_string(root.join(candidate)).ok())
}

fn top_level_lists(source: &str) -> Option<Vec<eseqlisp::parser::Expr>> {
    use eseqlisp::parser::{Parser, SpannedASTParser};
    let tokens = Parser::new(source.to_string()).parse_spanned().ok()?;
    SpannedASTParser::new(tokens).parse().ok()
}

fn list_head(expr: &eseqlisp::parser::Expr) -> Option<(&str, &[eseqlisp::parser::Expr])> {
    use eseqlisp::parser::ExprKind;
    let ExprKind::List(items) = &expr.kind else { return None };
    match &items.first()?.kind {
        ExprKind::Symbol(head) => Some((head.as_str(), items.as_slice())),
        _ => None,
    }
}

/// Whether a `(def-kind name …)` form's slots include `:sequencer` or
/// `:generator`, the two that publish something to play.
fn def_kind_form_plays(items: &[eseqlisp::parser::Expr]) -> bool {
    use eseqlisp::parser::ExprKind;
    items.iter().skip(2).any(|item| {
        matches!(&item.kind, ExprKind::Keyword(key)
            if matches!(key.trim_start_matches(':'), "sequencer" | "generator"))
    })
}

/// Whether `(def-kind kind_name …)` in `source` declares a `:sequencer` or
/// `:generator`. None when the source does not parse or holds no such form.
pub(crate) fn def_kind_plays(source: &str, kind_name: &str) -> Option<bool> {
    use eseqlisp::parser::ExprKind;
    top_level_lists(source)?.iter().find_map(|form| {
        let (head, items) = list_head(form)?;
        let named = matches!(items.get(1).map(|name| &name.kind), Some(ExprKind::Symbol(name)) if name == kind_name);
        (head == "def-kind" && named).then(|| def_kind_form_plays(items))
    })
}

/// Whether an instance of `kind_id` may publish something to play. False
/// only when its package's module is on disk and its `def-kind` declares
/// neither a `:sequencer` nor a `:generator` (a view-only kind such as
/// alez/mixer); unknown is true, so callers stay strict.
pub fn kind_may_play(kind_id: &str) -> bool {
    let Some(module) = declared_module_for_kind(kind_id) else { return true };
    let name = kind_name_of(kind_id);
    package_module_source(&module).and_then(|source| def_kind_plays(&source, name)) != Some(false)
}

/// Whether `source` (one module) declares at least one kind and gives the
/// scheduler nothing: every `def-kind` is view-only and no form defines a
/// sequencer, process, node, accumulator, MIDI FX or song.
pub(crate) fn source_is_view_only_kind_module(source: &str) -> bool {
    let Some(forms) = top_level_lists(source) else { return false };
    let mut kinds = 0;
    for form in &forms {
        let Some((head, items)) = list_head(form) else { continue };
        if PLAYING_HEADS.contains(&head) {
            return false;
        }
        if head == "def-kind" {
            if def_kind_form_plays(items) {
                return false;
            }
            kinds += 1;
        }
    }
    kinds > 0
}

/// Whether the scheduler's headless runtime may skip `(import module)`: an
/// installed package declares kinds in it and its source is a view-only
/// kind module ([`source_is_view_only_kind_module`]). Such a module usually
/// imports the factory UI (alez/mixer imports eseq.views), which needs
/// editor natives the scheduler runtime does not have.
pub fn scheduler_may_skip_import(module: &str) -> bool {
    module_needs_ui(module)
        || !declared_kinds_for_module(module).is_empty()
            && package_module_source(module).is_some_and(|source| source_is_view_only_kind_module(&source))
}

/// The names of the kinds `module`'s package marks `needs_ui` there
/// (`PackageKind::needs_ui`): the module cannot load without the editor.
fn needs_ui_kind_names(module: &str) -> Vec<String> {
    crate::app_paths::app_paths()
        .package_catalog()
        .package_for_module(module)
        .map(|package| {
            let kinds = package.manifest.kinds.iter();
            kinds.filter(|kind| kind.module == module && kind.needs_ui).map(|kind| kind.name.clone()).collect()
        })
        .unwrap_or_default()
}

fn module_needs_ui(module: &str) -> bool {
    !needs_ui_kind_names(module).is_empty()
}

/// `(def-kind name …)` forms of `source` cut down to their playing slots
/// (`:generator` / `:sequencer`, `:document`, `:routes`), for the kinds in
/// `names` that play, under `(module module)`. None when there is none.
pub(crate) fn headless_kind_stub(source: &str, module: &str, names: &[String]) -> Option<String> {
    use eseqlisp::parser::ExprKind;
    let text = |expr: &eseqlisp::parser::Expr| {
        let span = &expr.origin.primary_span;
        source.get(span.start_byte..span.end_byte)
    };
    let mut stubs = String::new();
    for form in top_level_lists(source)? {
        let Some(("def-kind", items)) = list_head(&form) else { continue };
        let Some(ExprKind::Symbol(name)) = items.get(1).map(|name| &name.kind) else { continue };
        if !names.contains(name) || !def_kind_form_plays(items) {
            continue;
        }
        stubs.push_str(&format!("(def-kind {name}"));
        let mut slots = items[2..].iter();
        while let (Some(key), Some(value)) = (slots.next(), slots.next()) {
            let ExprKind::Keyword(keyword) = &key.kind else { continue };
            if matches!(keyword.trim_start_matches(':'), "generator" | "sequencer" | "document" | "routes") {
                stubs.push_str(&format!("\n  :{} {}", keyword.trim_start_matches(':'), text(value)?));
            }
        }
        stubs.push_str(")\n");
    }
    (!stubs.is_empty()).then(|| format!("(module {module})\n{stubs}"))
}

/// What a headless runtime evaluates in place of `(import module)` for a
/// module whose kinds need the editor: their playing `def-kind` slots
/// ([`headless_kind_stub`]). None for any other module, when the kinds
/// have nothing to play, or when every one is already registered (the UI
/// runtime's full definition stands).
pub fn headless_kind_source(module: &str) -> Option<String> {
    let names = needs_ui_kind_names(module);
    if names.is_empty() {
        return None;
    }
    let registered = declared_kinds_for_module(module).iter().all(|kind| kind_is_registered(&kind.id));
    if registered {
        return None;
    }
    headless_kind_stub(&package_module_source(module)?, module, &names)
}

/// The modules `source` imports at top level that a headless runtime
/// registers from their `def-kind` forms instead ([`headless_kind_source`]).
pub fn headless_kind_modules(source: &str) -> Vec<String> {
    let mut modules: Vec<String> = Vec::new();
    for (module, _) in crate::app::import_forms(source) {
        if module_needs_ui(&module) && !modules.contains(&module) {
            modules.push(module);
        }
    }
    modules
}

/// `source` with its top-level `(import M …)` forms blanked (spaces, so
/// spans and line numbers hold) wherever `skip(M)`; the source unchanged
/// when it does not parse or nothing is skipped.
pub fn without_imports(source: &str, skip: impl Fn(&str) -> bool) -> String {
    use eseqlisp::parser::ExprKind;
    let Some(forms) = top_level_lists(source) else { return source.to_string() };
    let mut out = source.to_string();
    for form in forms.iter().rev() {
        let Some(("import", items)) = list_head(form) else { continue };
        let Some(ExprKind::Symbol(module)) = items.get(1).map(|module| &module.kind) else { continue };
        if !skip(module) {
            continue;
        }
        let span = &form.origin.primary_span;
        let Some(text) = out.get(span.start_byte..span.end_byte) else { continue };
        let blank: String = text.chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect();
        out.replace_range(span.start_byte..span.end_byte, &blank);
    }
    out
}

/// The package/module part of a kind id (`alez/neural:neural` -> `alez/neural`).
pub fn kind_package_of(kind_id: &str) -> &str {
    kind_id.rsplit_once(':').map(|(package, _)| package).unwrap_or("")
}

/// The published sequencer name of an instance. Unique per instance on
/// purpose: `GraphManifest::matches_overrides` falls back to a name match
/// within one owner (for legacy full-width ids), and two instances of one
/// kind sharing the kind's name would then read and write each other's
/// overrides. Views address an instance by value, never by this name.
pub fn instance_sequencer_name(kind_name: &str, id: u64) -> String {
    format!("{kind_name}#{id}")
}

/// What publishing instance `id` of `kind` hands the scheduler: the kind's
/// `:sequencer` manifest with the sequencer id == the instance id (spec §5).
/// `None` for a kind without a `:sequencer` slot.
pub fn instance_published_sequencer(
    kind: &KindDefinition,
    id: u64,
    owner_rack: Option<u64>,
) -> Option<PublishedSequencer> {
    if let Some(template) = &kind.generator {
        return Some(PublishedSequencer {
            id,
            name: instance_sequencer_name(&kind.name, id),
            resolution: template.resolution,
            tick_source: instance_generator_tick_source(&kind.id, id, &template.tick_source),
            requires: template.requires.clone(),
            graph: None,
            owner_rack,
            trigger_source: template
                .trigger_source
                .as_ref()
                .map(|body| instance_generator_tick_source(&kind.id, id, body)),
            before_steps: template.before_steps,
        });
    }
    let mut manifest = kind.sequencer.clone()?;
    manifest.id = id;
    manifest.name = instance_sequencer_name(&kind.name, id);
    manifest.owner_rack = owner_rack;
    if !kind.document.is_empty() {
        if let Some(body) = manifest.node.update_source.take() {
            manifest.node.update_source = Some(format!(
                "(let ((doc ({INSTANCE_DOCUMENT_NATIVE} {id} {}))) {body})",
                eseqlisp::vm::format_lisp_source(&EValue::String(kind.id.clone()))
            ));
        }
    }
    let requires = manifest.requires.clone();
    let before_steps = manifest.before_steps;
    Some(PublishedSequencer {
        id,
        name: manifest.name.clone(),
        resolution: Timebase::Sixteenth as u8,
        tick_source: String::new(),
        requires,
        graph: Some(manifest),
        owner_rack: None,
        trigger_source: None,
        before_steps,
    })
}

/// The scene-slot name that stores document `field` of instance `id`
/// (docs/jaki-kind-spec.md §3). The `%` prefix cannot be a `defscene` name.
pub fn instance_document_slot(id: u64, field: &str) -> String {
    format!("{INSTANCE_DOCUMENT_SLOT_PREFIX}{id}/{field}")
}

/// Prefix of every instance document slot name.
pub const INSTANCE_DOCUMENT_SLOT_PREFIX: &str = "%instance/";

/// The instance id a document slot name belongs to, if it is one.
pub fn instance_document_slot_owner(slot: &str) -> Option<u64> {
    let rest = slot.strip_prefix(INSTANCE_DOCUMENT_SLOT_PREFIX)?;
    rest.split_once('/')?.0.parse().ok()
}

/// A generator instance's shipped tick (or `:trigger`): the kind's body with
/// `self` bound to the instance's document, resolved from the scheduler
/// chunk's pattern.
pub fn instance_generator_tick_source(kind_id: &str, id: u64, body: &str) -> String {
    format!(
        "(let ((self ({INSTANCE_DOCUMENT_NATIVE} {id} {}))) {body})",
        eseqlisp::vm::format_lisp_source(&EValue::String(kind_id.to_string()))
    )
}

/// Scheduler native `(__instance-document id kind)`: the instance's document
/// fields as a map, so `self.field` in a generator tick reads them.
pub const INSTANCE_DOCUMENT_NATIVE: &str = "__instance-document";

/// Attach-time check of a package manifest's `kinds` against what `module`
/// actually registered (spec §8.1). A declared kind of this module that it
/// never `def-kind`s is an error; a `def-kind` missing from the manifest is
/// a warning (it works once loaded, but cannot be offered before attach).
/// Returns the warnings.
pub fn check_manifest_kinds(
    package: &eseqlisp::package::PackageManifest,
    module: &str,
) -> Result<Vec<String>, String> {
    let defined = kinds_defined_in_module(module);
    let missing: Vec<&str> = package
        .kinds
        .iter()
        .filter(|kind| kind.module == module)
        .filter(|kind| {
            let id = package.kind_id(&kind.name);
            !defined.iter().any(|defined| defined.id == id)
        })
        .map(|kind| kind.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} declares kind {} in {module}, but the module never def-kinds {}",
            package.name,
            missing
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(", "),
            if missing.len() == 1 { "it" } else { "them" },
        ));
    }
    Ok(defined
        .iter()
        .filter(|defined| {
            !package
                .kinds
                .iter()
                .any(|kind| package.kind_id(&kind.name) == defined.id)
        })
        .map(|defined| {
            format!(
                "def-kind '{}' in {module} is missing from {}'s manifest kinds; it cannot be offered before attach",
                defined.name, package.name
            )
        })
        .collect())
}

fn def_kind_symbol(value: &EValue) -> Option<String> {
    match value {
        EValue::Symbol(name) | EValue::String(name) | EValue::Keyword(name) => {
            Some(name.trim_start_matches(':').to_string())
        }
        _ => None,
    }
}

fn def_kind_list(value: &EValue) -> Option<Vec<EValue>> {
    match value {
        EValue::List(items) => Some(items.iter().map(|item| item.borrow().clone()).collect()),
        _ => None,
    }
}

/// Parse `def-kind` arguments into the host definition plus the VM schema.
/// `package` is the defining module's package name, if any.
pub fn parse_def_kind(
    args: &[EValue],
    module: Option<&str>,
    package: Option<&str>,
) -> Result<(KindDefinition, eseqlisp::vm::InstanceKindSchema), String> {
    let name = args
        .first()
        .and_then(def_kind_symbol)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "def-kind expects a kind name".to_string())?;
    if name.contains(':') {
        return Err(format!("def-kind {name}: a kind name cannot contain ':'"));
    }
    let id = kind_id(package, module, &name);
    let mut sequencer = None;
    let mut generator = None;
    let mut document = Vec::new();
    let mut schema = eseqlisp::vm::InstanceKindSchema::new(id.clone());
    let mut view = None;
    let mut keymap = None;
    let mut icon = None;
    let mut icon_fill = None;
    let mut on_create = None;
    let mut on_tick = None;
    let mut sidebar = None;
    let mut singleton = false;
    let mut routes: Vec<Vec<String>> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    let mut idx = 1;
    while idx < args.len() {
        let key = match &args[idx] {
            EValue::Keyword(key) => key.trim_start_matches(':').to_string(),
            _ => return Err(format!("def-kind {name}: expected :slot keyword/value pairs")),
        };
        let value = args
            .get(idx + 1)
            .ok_or_else(|| format!("def-kind {name}: missing value for :{key}"))?;
        match key.as_str() {
            "sequencer" => {
                if matches!(value, EValue::Nil) {
                    sequencer = None;
                } else {
                    let body = def_kind_list(value).ok_or_else(|| {
                        format!("def-kind {name}: :sequencer expects a def-sequencer body")
                    })?;
                    let mut sequencer_args = Vec::with_capacity(body.len() + 1);
                    sequencer_args.push(EValue::String(name.clone()));
                    sequencer_args.extend(body);
                    if !graph_mode_present(&sequencer_args) {
                        return Err(format!(
                            "def-kind {name}: :sequencer needs a graph body with a def-node"
                        ));
                    }
                    // The template never depends on where `def-kind` ran:
                    // parse with no owner (each instance sets its own id and
                    // owner at publish time), so a def-kind replayed inside a
                    // legacy rack scope registers the same definition as the
                    // scheduler's and the registry does not flip-flop.
                    let manifest = parse_graph_manifest_owned(&sequencer_args, None)
                        .map_err(|error| format!("def-kind {name} :sequencer: {error}"))?;
                    sequencer = Some(manifest);
                }
            }
            "generator" => {
                if matches!(value, EValue::Nil) {
                    generator = None;
                } else {
                    let body = def_kind_list(value).ok_or_else(|| {
                        format!("def-kind {name}: :generator expects a def-sequencer tick body")
                    })?;
                    let mut sequencer_args = Vec::with_capacity(body.len() + 1);
                    sequencer_args.push(EValue::String(name.clone()));
                    sequencer_args.extend(body);
                    if graph_mode_present(&sequencer_args) {
                        return Err(format!(
                            "def-kind {name}: :generator takes a :tick body; a graph goes in :sequencer"
                        ));
                    }
                    let template = published_sequencer_from_def_args(&sequencer_args)
                        .map_err(|error| format!("def-kind {name} :generator: {error}"))?;
                    generator = Some(template);
                }
            }
            // Entries are `(field default)` or `(field default type)`
            // (kind-bindings spec §3.3); eseqlisp parses both.
            "document" => {
                for entry in def_kind_list(value).unwrap_or_default() {
                    let field = KindField::from_entry(&name, "document", &entry)?;
                    let literal = crate::process::ProcessLiteral::from_value(&field.default)
                        .map_err(|error| {
                            format!("def-kind {name} :document {}: {error}", field.name)
                        })?;
                    document.push((field.name.clone(), literal));
                    schema = schema.with_document_field(field);
                }
            }
            "state" => {
                for entry in def_kind_list(value).unwrap_or_default() {
                    schema = schema.with_field(KindField::from_entry(&name, "state", &entry)?);
                }
            }
            "view" => {
                view = (!matches!(value, EValue::Nil)).then(|| value.clone());
            }
            "on-create" => {
                on_create = (!matches!(value, EValue::Nil)).then(|| value.clone());
            }
            "on-tick" => {
                on_tick = (!matches!(value, EValue::Nil)).then(|| value.clone());
            }
            "sidebar" => {
                sidebar = (!matches!(value, EValue::Nil)).then(|| value.clone());
            }
            "singleton" => {
                singleton = !matches!(value, EValue::Nil | EValue::Bool(false));
            }
            "routes" => {
                for path in def_kind_list(value).unwrap_or_default() {
                    let steps = def_kind_list(&path)
                        .and_then(|steps| steps.iter().map(def_kind_symbol).collect::<Option<Vec<_>>>())
                        .filter(|steps| !steps.is_empty())
                        .ok_or_else(|| {
                            format!("def-kind {name}: :routes expects paths like (rows * route)")
                        })?;
                    if !document.iter().any(|(field, _)| *field == steps[0]) {
                        return Err(format!(
                            "def-kind {name}: :routes path {} does not start at a :document field (declare :document first)",
                            steps.join(" ")
                        ));
                    }
                    routes.push(steps);
                }
            }
            "keymap" => {
                keymap = match value {
                    EValue::Nil => None,
                    EValue::String(mode) | EValue::Symbol(mode) | EValue::Keyword(mode) => {
                        Some(mode.trim_start_matches(':').to_string())
                            .filter(|mode| !mode.is_empty())
                    }
                    _ => {
                        return Err(format!(
                            "def-kind {name}: :keymap expects a mode name (string or symbol)"
                        ));
                    }
                };
            }
            "icon" => {
                icon = match value {
                    EValue::Nil => None,
                    EValue::String(widget) | EValue::Symbol(widget) => {
                        Some(widget.clone()).filter(|widget| !widget.is_empty())
                    }
                    _ => {
                        return Err(format!(
                            "def-kind {name}: :icon expects a defwidget name (string)"
                        ));
                    }
                };
            }
            "icon-fill" => {
                icon_fill = match value {
                    EValue::Nil => None,
                    color if eseqlisp::theme::parse_color_value(color).is_some() => {
                        Some(color.clone())
                    }
                    _ => {
                        return Err(format!(
                            "def-kind {name}: :icon-fill expects a color, e.g. '(0.56 0.36 0.96)"
                        ));
                    }
                };
            }
            "tags" => {
                if matches!(value, EValue::Nil) {
                    tags.clear();
                } else {
                    let entries = def_kind_list(value).ok_or_else(|| {
                        format!("def-kind {name}: :tags expects a list of tag strings")
                    })?;
                    let mut raw = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let Some(tag) = def_kind_symbol(&entry) else {
                            return Err(format!(
                                "def-kind {name}: :tags entries must be strings or symbols"
                            ));
                        };
                        raw.push(tag);
                    }
                    tags = eseqlisp::package::normalize_tags(raw.iter().map(String::as_str));
                }
            }
            other => return Err(format!("def-kind {name}: unknown slot :{other}")),
        }
        idx += 2;
    }
    // Reject what the evaluating VM would reject before anything reaches
    // the process-wide registry, so a bad `:state` never leaves a kind the
    // host can instantiate but no VM can hold a record for.
    schema.validate().map_err(|error| format!("def-kind {name}: {error}"))?;
    if sequencer.is_some() && generator.is_some() {
        return Err(format!(
            "def-kind {name}: a kind has one of :sequencer and :generator, not both"
        ));
    }
    let definition = KindDefinition {
        routes,
        tags,
        id,
        name,
        package: package.map(str::to_string),
        module: module.map(str::to_string),
        sequencer,
        generator,
        document,
        state_fields: schema.fields.iter().map(|field| field.name.clone()).collect(),
        has_view: view.is_some(),
        keymap: keymap.clone(),
    };
    Ok((
        definition,
        schema
            .with_view(view)
            .with_keymap(keymap)
            .with_icon(icon)
            .with_icon_fill(icon_fill)
            .with_on_create(on_create)
            .with_on_tick(on_tick)
            .with_sidebar(sidebar)
            .with_singleton(singleton),
    ))
}

/// Install `def-kind`. It registers the kind with the host registry and its
/// `:state`/`:view` schema with the evaluating VM, and returns the kind id.
/// It publishes nothing: instances are the host's, and the host re-publishes
/// the instances of a (re)registered kind when the registry version moves.
pub fn register_def_kind_native(runtime: &mut Runtime) {
    runtime.register_native_with_docs_and_keywords(
        "def-kind",
        DEF_KIND_SIGNATURE,
        DEF_KIND_DOCS,
        DEF_KIND_KEYWORDS.iter().copied(),
        move |args, ctx| {
            let module = ctx.current_module();
            let package = module.as_deref().and_then(package_name_for_module);
            let (definition, schema) =
                parse_def_kind(&args, module.as_deref(), package.as_deref())?;
            let id = definition.id.clone();
            register_kind(definition);
            ctx.register_instance_kind(schema);
            Ok(EValue::String(id))
        },
    );
    runtime.register_native_with_docs(
        "instance-tick-wake",
        "(instance-tick-wake instance)",
        "Wake an instance whose kind declares :on-tick: its hook runs again \
         every UI frame until it returns nil/false (spores-spec §5.5).",
        |args, ctx| match args.first() {
            Some(EValue::Instance(id)) => {
                ctx.wake_instance_tick(*id);
                Ok(EValue::Bool(true))
            }
            _ => Err("instance-tick-wake: expected an instance".into()),
        },
    );
}

/// The `owner` host field an instance record carries: `:project`, or the
/// owning rack's group id.
pub fn instance_owner_value(owner: crate::project::ProjectInstanceOwner) -> EValue {
    match owner {
        crate::project::ProjectInstanceOwner::Project => EValue::Keyword("project".to_string()),
        crate::project::ProjectInstanceOwner::Rack(group_id) => EValue::Number(group_id as f64),
    }
}

/// Drop every live instance record in a VM (their handles turn stale). The
/// UI runs it when `ProjectInstances::generation` moves (project open / new
/// project), so :state cells of one project never survive into another that
/// happens to reuse the same id and kind. Returns whether anything dropped.
pub fn drop_all_instance_records(runtime: &mut Runtime) -> bool {
    let mut changed = false;
    for id in runtime.live_instances() {
        changed |= runtime.drop_instance(id);
    }
    changed
}

/// Mirror the project's instance list into a VM's instance records (the
/// chunk-1 record API): create the record of every instance whose kind this
/// VM has registered, push `owner` / `label`, and drop the records of
/// instances that are gone (their handles turn stale). An instance whose
/// kind is not registered here yet keeps no record until it is. Returns
/// whether anything changed; the caller runs its reactive cycle.
pub fn sync_instance_records(
    runtime: &mut Runtime,
    instances: &crate::project::ProjectInstances,
) -> bool {
    let mut changed = false;
    for id in runtime.live_instances() {
        let wanted = instances.get(id).is_some_and(|instance| {
            runtime.instance_kind(id).as_deref() == Some(instance.kind.as_str())
                && runtime.instance_kind_schema(&instance.kind).is_some()
        });
        if !wanted {
            changed |= runtime.drop_instance(id);
        }
    }
    for instance in &instances.list {
        if runtime.instance_kind_schema(&instance.kind).is_none() {
            continue;
        }
        if !runtime.instance_is_live(instance.id) {
            if let Err(error) = runtime.create_instance(instance.id, &instance.kind) {
                eprintln!("metal_seq: instance {} ({}): {error}", instance.id, instance.kind);
                continue;
            }
            changed = true;
        }
        let owner = instance_owner_value(instance.owner);
        if runtime.instance_field(instance.id, "owner").ok().as_ref() != Some(&owner) {
            let _ = runtime.set_instance_builtin_field(
                instance.id,
                eseqlisp::vm::InstanceBuiltinField::Owner,
                owner,
            );
            changed = true;
        }
        let label = EValue::String(instance.label.clone());
        if runtime.instance_field(instance.id, "label").ok().as_ref() != Some(&label) {
            let _ = runtime.set_instance_builtin_field(
                instance.id,
                eseqlisp::vm::InstanceBuiltinField::Label,
                label,
            );
            changed = true;
        }
    }
    changed
}

/// Run the kind's `:on-create` with the fresh instance `id` (spec §11):
/// the host calls it once, after a user-created instance's sequencer is
/// published and its record exists, so `graph-*` writes in the hook land on
/// that instance's overrides. Never for a duplicate, kit load, migration or
/// reopened project: those carry their document state already. Returns
/// whether a hook ran; an instance with no record here, or a kind without
/// `:on-create`, is a quiet no-op.
pub fn run_instance_on_create(runtime: &mut Runtime, id: u64) -> Result<bool, String> {
    let Some(kind) = runtime.instance_kind(id).map(str::to_string) else {
        return Ok(false);
    };
    let Some(hook) = runtime
        .instance_kind_schema(&kind)
        .and_then(|schema| schema.on_create.clone())
    else {
        return Ok(false);
    };
    runtime
        .invoke(hook, vec![EValue::Instance(id)])
        .map_err(|error| format!("{} :on-create: {error:?}", kind_name_of(&kind)))?;
    Ok(true)
}

/// The key scope an instance's view renders in (spec §7): widget and
/// subtree keys become `instance:<id>::<key>`.
pub fn instance_key_scope(id: u64) -> String {
    format!("instance:{id}")
}

/// The buffer an instance's view renders into: `*<kind> · <label>*`.
pub fn instance_view_buffer_name(kind_name: &str, label: &str) -> String {
    format!("*{kind_name} · {label}*")
}

/// One instance view buffer as the host shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceView {
    pub id: u64,
    pub buffer: String,
    /// The tab label: the instance's label.
    pub label: String,
    /// The kind's `:keymap` mode, if any.
    pub keymap: Option<String>,
    /// The buffer the kind's `:sidebar` renders into, if it has one
    /// (spores-spec §8.1): the view buffer's name plus ` sidebar`.
    pub sidebar: Option<String>,
}

/// The sidebar buffer of the instance whose view buffer is `view_buffer`.
pub fn instance_sidebar_buffer_name(view_buffer: &str) -> String {
    format!("{} sidebar*", view_buffer.trim_end_matches('*'))
}

/// The key scope of instance `id`'s sidebar buffer: its own, so its keyed
/// widgets never collide with the view's.
pub fn instance_sidebar_key_scope(id: u64) -> String {
    format!("instance:{id}:sidebar")
}

/// The existing project instance a create of `kind` should open instead,
/// when the kind is `:singleton` and the project already holds one.
pub fn singleton_instance(
    runtime: &Runtime,
    instances: &crate::project::ProjectInstances,
    kind: &str,
) -> Option<u64> {
    runtime.instance_kind_schema(kind).filter(|schema| schema.singleton)?;
    instances.list.iter().find(|instance| instance.kind == kind).map(|instance| instance.id)
}

/// What [`sync_instance_view_buffers`] changed; the UI mirrors these into
/// editor buffers and step tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstanceViewChange {
    /// A new binding (new instance, loaded project, or a kind that just
    /// gained a `:view`): create its buffer and tab.
    Added(InstanceView),
    /// A rename moved the binding from `old` to the view's buffer.
    Renamed { old: String, view: InstanceView },
    /// The instance is gone (or lost its record / `:view`).
    Removed { id: u64, buffer: String },
    /// The instance's `:sidebar` buffer was bound (create its buffer).
    SidebarAdded { id: u64, buffer: String },
    /// The instance's `:sidebar` buffer was unbound (drop its buffer).
    SidebarRemoved { id: u64, buffer: String },
}

/// The view buffers every instance should have: each live record in this
/// runtime whose kind has a `:view`, named `*<kind> · <label>*`. Two
/// instances whose names would coincide (same kind and label) are told
/// apart by id.
pub fn desired_instance_views(
    runtime: &Runtime,
    instances: &crate::project::ProjectInstances,
) -> Vec<InstanceView> {
    let mut views: Vec<InstanceView> = instances
        .list
        .iter()
        .filter(|instance| runtime.instance_is_live(instance.id))
        .filter_map(|instance| {
            let schema = runtime.instance_kind_schema(&instance.kind)?;
            schema.view.as_ref()?;
            Some(InstanceView {
                id: instance.id,
                buffer: instance_view_buffer_name(kind_name_of(&instance.kind), &instance.label),
                label: instance.label.clone(),
                keymap: schema.keymap.clone(),
                sidebar: schema.sidebar.is_some().then(String::new),
            })
        })
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for view in &views {
        *counts.entry(view.buffer.clone()).or_default() += 1;
    }
    for view in &mut views {
        if counts.get(&view.buffer).copied().unwrap_or(0) > 1 {
            let base = view.buffer.trim_end_matches('*').to_string();
            view.buffer = format!("{base} #{}*", view.id);
        }
        if view.sidebar.is_some() {
            view.sidebar = Some(instance_sidebar_buffer_name(&view.buffer));
        }
    }
    views
}

/// Reconcile the runtime's bound instance view buffers with the instance
/// list (spec §7): bind a buffer per live instance whose kind has a
/// `:view`, retarget it on rename, unbind it when the instance, its record
/// or its kind's `:view` goes. `reset` unbinds every instance view first
/// (project open / new project: the new project's instances start with new
/// buffers and tabs even when ids coincide). Bindings that are not instance
/// views are left alone. Returns the changes plus every current view.
pub fn sync_instance_view_buffers(
    runtime: &mut Runtime,
    instances: &crate::project::ProjectInstances,
    reset: bool,
) -> (Vec<InstanceViewChange>, Vec<InstanceView>) {
    let mut changes = Vec::new();
    let mut bound: BTreeMap<u64, String> = BTreeMap::new();
    for (target, view) in runtime.bound_view_buffers() {
        if let eseqlisp::vm::BoundView::Instance(id) = view {
            if reset {
                runtime.unbind_view_buffer(&target);
                changes.push(InstanceViewChange::Removed { id, buffer: target });
            } else {
                bound.insert(id, target);
            }
        }
    }
    let desired = desired_instance_views(runtime, instances);
    let wanted: HashMap<u64, &InstanceView> = desired.iter().map(|view| (view.id, view)).collect();
    // Removals first, so a freed name can be taken by a rename below.
    for (id, target) in bound.clone() {
        if !wanted.contains_key(&id) {
            runtime.unbind_view_buffer(&target);
            bound.remove(&id);
            changes.push(InstanceViewChange::Removed { id, buffer: target });
        }
    }
    // Renames next. A rename onto a name another instance still holds (two
    // labels swapped) cannot retarget; it unbinds now and binds as new.
    let mut pending = Vec::new();
    for view in &desired {
        let Some(old) = bound.get(&view.id).cloned() else {
            pending.push(view);
            continue;
        };
        if old == view.buffer {
            continue;
        }
        if runtime.retarget_view_buffer(&old, &view.buffer) {
            bound.insert(view.id, view.buffer.clone());
            changes.push(InstanceViewChange::Renamed { old, view: view.clone() });
        } else {
            runtime.unbind_view_buffer(&old);
            bound.remove(&view.id);
            changes.push(InstanceViewChange::Removed { id: view.id, buffer: old });
            pending.push(view);
        }
    }
    for view in pending {
        runtime.bind_view_buffer(
            &view.buffer,
            eseqlisp::vm::BoundView::Instance(view.id),
            Some(instance_key_scope(view.id)),
        );
        changes.push(InstanceViewChange::Added(view.clone()));
    }
    sync_instance_sidebar_buffers(runtime, &desired, reset, &mut changes);
    (changes, desired)
}

/// [`sync_instance_view_buffers`] for `:sidebar` buffers: bind one per
/// desired view with a sidebar, unbind those no longer wanted (or renamed:
/// a sidebar has no tab, so a rename is an unbind and a fresh bind).
fn sync_instance_sidebar_buffers(
    runtime: &mut Runtime,
    desired: &[InstanceView],
    reset: bool,
    changes: &mut Vec<InstanceViewChange>,
) {
    let mut bound: BTreeMap<u64, String> = BTreeMap::new();
    for (target, view) in runtime.bound_view_buffers() {
        if let eseqlisp::vm::BoundView::InstanceSidebar(id) = view {
            bound.insert(id, target);
        }
    }
    let wanted: HashMap<u64, &str> = desired
        .iter()
        .filter_map(|view| Some((view.id, view.sidebar.as_deref()?)))
        .collect();
    for (id, target) in &bound {
        if reset || wanted.get(id) != Some(&target.as_str()) {
            runtime.unbind_view_buffer(target);
            changes.push(InstanceViewChange::SidebarRemoved { id: *id, buffer: target.clone() });
        }
    }
    for view in desired {
        let Some(buffer) = view.sidebar.as_deref() else {
            continue;
        };
        if !reset && bound.get(&view.id).map(String::as_str) == Some(buffer) {
            continue;
        }
        runtime.bind_view_buffer(
            buffer,
            eseqlisp::vm::BoundView::InstanceSidebar(view.id),
            Some(instance_sidebar_key_scope(view.id)),
        );
        changes.push(InstanceViewChange::SidebarAdded { id: view.id, buffer: buffer.to_string() });
    }
}

#[cfg(test)]
mod tests {

    /// `:singleton` (spores-spec §8.1): a create of a singleton kind the
    /// project already holds resolves to that instance; other kinds never do.
    #[test]
    fn singleton_kinds_resolve_to_their_existing_instance() {
        clear_kind_registry();
        let mut runtime = Runtime::new();
        register_def_kind_native(&mut runtime);
        runtime
            .eval_str("(def-kind solo :state ((x 0)) :singleton true)\n(def-kind many :state ((x 0)))")
            .expect("kinds");
        let mut instances = crate::project::ProjectInstances::default();
        assert_eq!(singleton_instance(&runtime, &instances, "scratch:solo"), None);
        for (id, kind) in [(3, "scratch:solo"), (4, "scratch:many")] {
            instances.list.push(crate::project::ProjectInstance {
                id,
                kind: kind.to_string(),
                owner: crate::project::ProjectInstanceOwner::Project,
                label: String::new(),
            });
        }
        assert_eq!(singleton_instance(&runtime, &instances, "scratch:solo"), Some(3));
        assert_eq!(singleton_instance(&runtime, &instances, "scratch:many"), None);
        let schema = runtime.instance_kind_schema("scratch:solo").expect("schema");
        assert!(schema.singleton && schema.sidebar.is_none());
        clear_kind_registry();
    }

    /// A kind whose module needs the editor registers headlessly from its
    /// `def-kind` form's playing slots: the view, the tick and anything
    /// else that reaches the UI is left out; a kind that plays nothing, or
    /// is not asked for, yields no stub.
    #[test]
    fn a_headless_kind_stub_keeps_only_the_playing_slots() {
        let source = "(module pkg.kind)\n(import pkg.ui :as ui)\n\
            (def-kind player\n  :view (ui/panel self)\n  :generator (:resolution :16 :tick (pkg.hits/tick self))\n  \
            :on-tick ui/tick\n  :document ((hits (list))))\n\
            (def-kind viewer :view (ui/panel self) :document ((n 0)))\n\
            (def-kind other :generator (:tick (seq-emit 0 0 1)))\n";
        let names = vec!["player".to_string(), "viewer".to_string()];
        assert_eq!(
            headless_kind_stub(source, "pkg.kind", &names).as_deref(),
            Some("(module pkg.kind)\n(def-kind player\n  :generator (:resolution :16 :tick (pkg.hits/tick self))\n  :document ((hits (list))))\n")
        );
        assert_eq!(headless_kind_stub(source, "pkg.kind", &["viewer".to_string()]), None);
    }

    /// `:on-tick` (spores-spec §5.5): an awake instance ticks once per frame
    /// with dt, a falsy return sleeps it, `instance-tick-wake` wakes it, and
    /// a runtime without tick kinds runs nothing.
    #[test]
    fn on_tick_runs_per_frame_until_it_sleeps_and_wakes_on_demand() {
        use std::time::{Duration, Instant};
        clear_kind_registry();
        let mut runtime = Runtime::new();
        register_def_kind_native(&mut runtime);
        let t0 = Instant::now();
        assert!(!runtime.run_instance_ticks(t0), "no tick kinds: nothing runs");
        assert!(!runtime.instance_ticks_active());
        runtime
            .eval_str(
                "(def spring-tick (self dt)\n\
                   (let ((nx (* self.x 0.5)))\n\
                     (set! self.ticks (+ self.ticks 1))\n\
                     (set! self.dt dt)\n\
                     (set! self.x nx)\n\
                     (> nx 0.2)))\n\
                 (def-kind spring :state ((x 1.0) (ticks 0) (dt 0))\n\
                   :on-tick spring-tick)",
            )
            .expect("def-kind with :on-tick");
        runtime.create_instance(7, "scratch:spring").expect("instance");
        let field = |runtime: &Runtime, name: &str| match runtime.instance_field(7, name) {
            Ok(EValue::Number(n)) => n,
            other => panic!("{name}: {other:?}"),
        };
        // x: 1 -> 0.5 (awake) -> 0.25 (awake) -> 0.125 (sleeps).
        assert!(runtime.run_instance_ticks(t0));
        assert!(runtime.instance_ticks_active());
        assert!((field(&runtime, "dt") - 1.0 / 60.0).abs() < 1e-9, "first tick is nominal");
        assert!(runtime.run_instance_ticks(t0 + Duration::from_millis(20)));
        assert!((field(&runtime, "dt") - 0.020).abs() < 1e-6);
        assert!(runtime.run_instance_ticks(t0 + Duration::from_millis(40)));
        assert_eq!(field(&runtime, "ticks"), 3.0);
        assert!(!runtime.instance_ticks_active(), "falsy return sleeps");
        assert!(!runtime.run_instance_ticks(t0 + Duration::from_millis(60)));
        assert_eq!(field(&runtime, "ticks"), 3.0);
        // Wake it: it ticks again.
        let wake = runtime
            .eval_str("(lambda (i) (instance-tick-wake i))")
            .expect("wake fn")
            .expect("lambda");
        runtime.invoke(wake, vec![EValue::Instance(7)]).expect("wake");
        assert!(runtime.instance_ticks_active());
        assert!(runtime.run_instance_ticks(t0 + Duration::from_secs(5)));
        assert_eq!(field(&runtime, "ticks"), 4.0);
        assert!((field(&runtime, "dt") - 1.0 / 60.0).abs() < 1e-9, "dt after a pause is nominal");
        clear_kind_registry();
    }

    /// A view-only kind (no `:sequencer`, no `:generator`) cannot play; one
    /// with a tick or graph may; a kind the source does not define (here
    /// only commented out), or a source that does not parse, is unknown.
    #[test]
    fn only_a_def_kind_without_sequencer_or_generator_is_known_not_to_play() {
        let source = "(module m)\n;; (def-kind ghost :generator (tick))\n\
                      (def-kind mixer :document () :view panel)\n\
                      (def-kind walker :document ((n 4)) :generator (:tick (fn (s) s)))\n\
                      (def-kind net :sequencer (graph))\n";
        assert_eq!(def_kind_plays(source, "mixer"), Some(false));
        assert_eq!(def_kind_plays(source, "walker"), Some(true));
        assert_eq!(def_kind_plays(source, "net"), Some(true));
        assert_eq!(def_kind_plays(source, "ghost"), None);
        assert_eq!(def_kind_plays("(def-kind mixer", "mixer"), None);
    }

    /// A module is view-only when it has kinds and every one is a view, and
    /// nothing else in it gives the scheduler work.
    #[test]
    fn view_only_kind_modules_have_kinds_and_nothing_to_play() {
        let view = "(module v)\n(import eseq.views :as views)\n(defwidget panel (self) nil)\n(def-kind v :view panel)\n";
        assert!(source_is_view_only_kind_module(view));
        assert!(!source_is_view_only_kind_module("(module lib)\n(def f () 1)\n"));
        assert!(!source_is_view_only_kind_module(&format!("{view}(def-kind t :generator (:tick f))\n")));
        assert!(!source_is_view_only_kind_module(&format!("{view}(def-process \"p\" :run 1)\n")));
    }

    /// Skipped imports are blanked in place: the other forms keep their
    /// byte offsets and lines, and an import of the same module inside a
    /// form is not touched.
    #[test]
    fn without_imports_blanks_only_skipped_top_level_imports() {
        let source = "(import a.seq)\n\n(import b.view :as v)\n(do (import b.view))\n";
        let out = without_imports(source, |module| module == "b.view");
        let blank = " ".repeat("(import b.view :as v)".len());
        assert_eq!(out, format!("(import a.seq)\n\n{blank}\n(do (import b.view))\n"));
        assert_eq!(without_imports("(import b.view", |_| true), "(import b.view");
    }
    use super::*;

    fn manifest(kinds: &[(&str, &str)]) -> eseqlisp::package::PackageManifest {
        serde_json::from_value(serde_json::json!({
            "name": "alec/neural",
            "version": "1",
            "kinds": kinds
                .iter()
                .map(|(name, module)| serde_json::json!({"name": name, "module": module}))
                .collect::<Vec<_>>(),
        }))
        .expect("manifest")
    }

    fn defined(name: &str, module: &str) -> KindDefinition {
        KindDefinition {
            routes: Vec::new(),
            tags: Vec::new(),
            id: kind_id(Some("alec/neural"), Some(module), name),
            name: name.to_string(),
            package: Some("alec/neural".to_string()),
            module: Some(module.to_string()),
            sequencer: None,
            generator: None,
            document: Vec::new(),
            state_fields: Vec::new(),
            has_view: false,
            keymap: None,
        }
    }

    #[test]
    fn kind_ids_prefer_the_package_then_the_module_then_scratch() {
        assert_eq!(kind_id(Some("alez/neural"), Some("alez.neural.x"), "neural"), "alez/neural:neural");
        assert_eq!(kind_id(None, Some("demos.graph"), "neural"), "demos.graph:neural");
        assert_eq!(kind_id(None, None, "neural"), "scratch:neural");
        assert_eq!(kind_name_of("alez/neural:neural"), "neural");
        assert_eq!(kind_package_of("alez/neural:neural"), "alez/neural");
    }

    #[test]
    fn manifest_kinds_missing_def_kind_is_an_error_and_undeclared_def_kind_a_warning() {
        clear_kind_registry();
        let module = "alec.neural.seq";
        let declared = manifest(&[("neural", module), ("other", "alec.neural.elsewhere")]);
        let error = check_manifest_kinds(&declared, module).expect_err("never def-kinded");
        assert!(error.contains("'neural'"), "{error}");
        assert!(!error.contains("'other'"), "only this module's kinds are checked: {error}");

        assert!(register_kind(defined("neural", module)));
        assert!(!register_kind(defined("neural", module)), "identical re-registration is a no-op");
        assert_eq!(check_manifest_kinds(&declared, module), Ok(Vec::new()));

        register_kind(defined("extra", module));
        let warnings = check_manifest_kinds(&declared, module).expect("warnings only");
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("'extra'"), "{warnings:?}");
    }
}
