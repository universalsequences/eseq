use super::SOURCE_ORIGIN_NATIVE;
use crate::parser::Expression;
use crate::vm::KindKey;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// The legacy binding natives removed in eseq-0l17.80 (kind-bindings spec
/// §11, §14.4), each with its migration hint. A use is a compile error
/// unless the unit (or an earlier one) defines the name itself, so a
/// module's own `(def bind (name) …)` keeps working.
pub const REMOVED_BINDING_FORMS: &[(&str, &str)] = &[
    (
        "bind-seq",
        "bind-seq was removed; bind an eseq.kinds instance field with #', \
         e.g. #'transport.playing or (let ((t (nth (tracks) 0))) #'t.volume)",
    ),
    (
        "bind-seq-nth",
        "bind-seq-nth was removed; bind a field of the indexed eseq.kinds \
         instance, e.g. (let ((t (nth (tracks) 0))) #'t.volume)",
    ),
    (
        "bind",
        "bind was removed; bind an eseq.kinds instance field with #', \
         e.g. #'t.volume (or #'NS.field on a live host namespace such as THEME)",
    ),
    (
        "bind-nth",
        "bind-nth was removed; bind a field of the indexed eseq.kinds \
         instance, e.g. (let ((t (nth (tracks) 0))) #'t.volume)",
    ),
    (
        "reactive-get",
        "reactive-get was removed; read the eseq.kinds instance field as a \
         value, e.g. t.volume (or NS.field on a live host namespace)",
    ),
    (
        "reactive-set",
        "reactive-set was removed; write a writable eseq.kinds instance \
         field, e.g. (set! t.volume 0.5) (or (set! NS.field v) on a writable \
         host namespace)",
    ),
];

/// Host namespaces deleted with their publishers (eseq-0l17.78, .80):
/// `NS.field` and `#'NS.field` on one that is not registered is a compile
/// error naming eseq.kinds. A live namespace (THEME, MIDI, …) is untouched.
pub const REMOVED_HOST_NAMESPACES: &[&str] = &["SEQ", "SEQV", "EXPORT", "AGENT"];

/// What a removed host namespace path says (see [`REMOVED_HOST_NAMESPACES`]).
fn removed_namespace_message(path: &str, write: bool) -> String {
    if write {
        format!(
            "{path} was removed; write a writable eseq.kinds instance field, \
             e.g. (set! t.volume 0.5)"
        )
    } else {
        format!(
            "{path} was removed; read the eseq.kinds instance fields, \
             e.g. (map (lambda (t) t.color) (tracks))"
        )
    }
}

/// The removed binding forms (see [`REMOVED_BINDING_FORMS`]) and removed
/// host namespace paths (see [`REMOVED_HOST_NAMESPACES`]) that `exprs`
/// use, as the compile errors they would raise, found without compiling.
///
/// For a host that splices many independent sources into one unit (the
/// custom instrument and effect UIs): a compile error fails the whole
/// unit, so one stale source (a user instrument still calling
/// `reactive-get`) would take every other source down with it. The host
/// drops the stale source instead. Conservative: a name the sources bind
/// anywhere (a `def…` name, a parameter, a `let` name) is not reported, so
/// a source that defines its own `bind` keeps working; anything this
/// misses still fails in the compiler as before.
pub fn removed_form_uses(exprs: &[Expression]) -> Vec<String> {
    fn bind_symbols(expr: Option<&Expression>, bound: &mut HashSet<String>) {
        if let Some(Expression::List(names)) = expr {
            for name in names {
                match name {
                    Expression::Symbol(name) => {
                        bound.insert(name.clone());
                    }
                    // A `let` binding pair: `(name value)`.
                    Expression::List(pair) => {
                        if let Some(Expression::Symbol(name)) = pair.first() {
                            bound.insert(name.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Pass 1: every name the sources bind, whatever its scope.
    let mut bound = HashSet::new();
    let mut stack: Vec<&Expression> = exprs.iter().collect();
    while let Some(expr) = stack.pop() {
        let items = match expr {
            Expression::List(items) => items,
            Expression::Quasiquote(inner)
            | Expression::Unquote(inner)
            | Expression::UnquoteSplicing(inner) => {
                stack.push(inner);
                continue;
            }
            _ => continue,
        };
        match items.first() {
            Some(Expression::Symbol(head)) if head.starts_with("def") => {
                if let Some(Expression::Symbol(name)) = items.get(1) {
                    bound.insert(name.clone());
                }
                // `(def name (params) body…)`; `(def name (value))` has no body.
                if items.len() >= 4 {
                    bind_symbols(items.get(2), &mut bound);
                }
            }
            Some(Expression::Symbol(head)) if matches!(head.as_str(), "lambda" | "fn") => {
                bind_symbols(items.get(1), &mut bound);
            }
            Some(Expression::Symbol(head)) if head.starts_with("let") => {
                bind_symbols(items.get(1), &mut bound);
            }
            _ => {}
        }
        stack.extend(items.iter());
    }

    // Pass 2: the uses, in source order, each message once.
    #[derive(Clone, Copy)]
    enum Position { Read, Write, Binding }
    let mut messages: Vec<String> = Vec::new();
    let mut stack: Vec<(&Expression, Position)> =
        exprs.iter().rev().map(|expr| (expr, Position::Read)).collect();
    while let Some((expr, position)) = stack.pop() {
        let message = match expr {
            Expression::Symbol(name) => {
                if let Some((form, message)) =
                    REMOVED_BINDING_FORMS.iter().find(|(form, _)| form == name)
                {
                    (!bound.contains(*form)).then(|| message.to_string())
                } else if let Some((head, rest)) = name.split_once('.')
                    && REMOVED_HOST_NAMESPACES.contains(&head)
                    && !bound.contains(head)
                    && !rest.is_empty()
                {
                    Some(match position {
                        Position::Read => removed_namespace_message(name, false),
                        Position::Write => removed_namespace_message(name, true),
                        Position::Binding => {
                            let field = rest.split('.').next().unwrap_or_default();
                            format!(
                                "#'{head}.{field} was removed; bind an eseq.kinds instance field \
                                 instead, e.g. #'transport.playing or #'t.volume"
                            )
                        }
                    })
                } else {
                    None
                }
            }
            Expression::Quasiquote(inner)
            | Expression::Unquote(inner)
            | Expression::UnquoteSplicing(inner) => {
                stack.push((inner, Position::Read));
                None
            }
            Expression::List(items) => {
                let position_of_second = match items.first() {
                    Some(Expression::Symbol(head)) if head == "set!" => Position::Write,
                    Some(Expression::Symbol(head)) if head == crate::parser::FUNCTION_FORM => {
                        Position::Binding
                    }
                    _ => Position::Read,
                };
                for (index, item) in items.iter().enumerate().rev() {
                    let position = if index == 1 { position_of_second } else { Position::Read };
                    stack.push((item, position));
                }
                None
            }
            // A quoted list or symbol is data, not code.
            _ => None,
        };
        if let Some(message) = message
            && !messages.contains(&message)
        {
            messages.push(message);
        }
    }
    messages
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReactiveChunkKind { Derived, View, Observer }

#[derive(Debug, Clone)]
pub struct Chunk {
    pub ops: Vec<OpCode>,
    pub constants: Vec<f64>,
    pub strings: Vec<String>, // string constants pool
    pub symbols: Vec<String>,
    pub upvalues: Vec<String>,
    pub source_symbol: Option<String>,
    /// The named function whose body this chunk's code is written in,
    /// qualified by its module as `override` names it: its own
    /// `source_symbol`, or for a lambda or a subtree/effect body the
    /// enclosing chunk's owner; `None` for a unit's top level and for
    /// chunks the VM builds itself. Set by [`Compiler::new_chunk`].
    pub owner_symbol: Option<String>,
    pub source_file: Option<PathBuf>,
    /// The module the chunk's code was compiled under (spec §5): `None`
    /// for the implicit `eseq.vanilla`. Lets runtime registration forms
    /// (widget `:key`, `bind-key`, `define-mode`, …) know the module
    /// current at the executing call site.
    pub source_module: Option<String>,
    /// Macro-expansion origins referenced by this chunk's
    /// `OpCode::ExpansionOriginBegin(idx)`. Kept out of the op stream so
    /// `OpCode` stays `Copy` and the VM fetches ops without cloning.
    pub origins: Vec<std::rc::Rc<ExpansionOrigin>>,
    /// `Some` only for a function whose argument list declares `&optional`,
    /// `&rest` or `&key`; plain fixed-arity functions keep the direct call
    /// path. See [`LambdaList`].
    pub lambda_list: Option<std::rc::Rc<LambdaList>>,
}

/// How a call binds its arguments to a function that declares `&optional`,
/// `&rest` or `&key` (Common Lisp lambda-list conventions). Locals are laid
/// out `required… optional… [rest] key…`; an optional or key local the call
/// leaves unsupplied stays unbound, and the function's prologue
/// (`OpCode::JumpIfLocalBound`) fills it with its default.
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaList {
    pub required: usize,
    pub optional: usize,
    pub rest: bool,
    /// Keyword names (without the colon), in local order after the rest
    /// local.
    pub keys: Vec<String>,
    pub allow_other_keys: bool,
}

impl LambdaList {
    /// The `&rest` local, when the list declares one.
    pub fn rest_slot(&self) -> usize {
        self.required + self.optional
    }

    /// The first `&key` local.
    pub fn key_base(&self) -> usize {
        self.rest_slot() + usize::from(self.rest)
    }
}

#[derive(Debug)]
enum SymbolResolution {
    Global(usize),
    Upvalue(usize),
    Local(usize),
}

struct Scope {
    pub chunk_idx: usize,
    pub symbols: Vec<String>,
    pub upvalues: Vec<String>,
}

pub enum CompilerError {
    UnknownOperator,
    InvalidArg,
    /// A resolution error with a human-readable message (unknown import
    /// alias/namespace, malformed `module`/`import` forms).
    Message(String),
}

fn compiler_error_description(error: &CompilerError) -> &str {
    match error {
        CompilerError::UnknownOperator => "unknown operator",
        CompilerError::InvalidArg => "invalid argument",
        CompilerError::Message(message) => message,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExpansionOrigin {
    pub macro_name: String,
    pub source: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub revision: String,
}

impl ExpansionOrigin {
    pub fn diagnostic(&self) -> String {
        format!(
            "expanded from `{}` at {}:{} (revision {})",
            self.macro_name, self.source, self.start_byte, self.revision
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub enum OpCode {
    Push,
    PushConst(usize), // const idx
    PushStr(usize),   // string const idx
    Dup,
    Pop,
    Load(usize),
    LoadGlobal(usize),
    LoadLocal(usize),
    LoadUpvalue(usize),
    StoreGlobal(usize),
    StoreLocal(usize),
    StoreUpvalue(usize),
    StoreState(u32),
    StoreField(usize),
    Store(usize),
    Add(usize),
    Mul(usize),
    Sub(usize),
    Div(usize),
    Min(usize),
    Max(usize),
    Eq,
    Lt,
    Gt,
    Lte,
    Gte,
    MakeList(usize),
    ConcatLists(usize),
    Call(usize),
    MakeFunc(usize),
    MakeClosure(usize, usize),
    Eval,                    // pop a string, eval it in the current VM context, push result
    PushKeyword(usize),      // push Value::Keyword from strings pool
    PushSymbol(usize),       // push Value::Symbol from strings pool (quoted symbol)
    InitDerived(u32, usize), // node id, chunk idx
    InitEffect(u32, usize),  // node id, chunk idx
    InitObserver(u32, usize), // nonvisual reactive effect
    InitNamedEffect(u32, usize, usize), // node id, chunk idx, target buffer name string idx
    InitState(u32),          // node id
    LoadDerived(u32),        // load derived node cached value
    LoadState(u32),          // load state node current value
    DerivedBegin(u32),
    DerivedEnd(u32),
    EffectBegin(u32),
    EffectEnd(u32),
    /// Render a host-bound view buffer's view (instance-kinds spec §7): the
    /// effect node's bound callable, or its instance's kind `:view` called
    /// with the instance. Only chunks the VM synthesizes for
    /// `VM::bind_view_buffer` contain it.
    CallBoundView(u32),
    SubtreeBegin,
    SubtreeEnd,
    LoadReactive(usize, usize),    // namespace idx, field idx
    LoadReactiveNth(usize, usize), // namespace idx, field idx; pops list index from stack
    LoadReactiveLen(usize, usize), // namespace idx, field idx; pushes list length
    StoreReactive(usize, usize),   // namespace idx, field idx
    GetField(usize),               // pop a map, push map[strings[idx]]
    GetFieldNth(usize),            // pop an index and a map/instance, push (nth x.field index)
    EmitTree,                      // pop widget tree from stack and route it to the runtime
    Return,
    Jump(usize),
    JumpIfFalse(usize),
    PushBool(bool),
    PushNil,
    /// Skip `offset` ops when local `idx` is bound (an optional or key
    /// argument the call supplied); otherwise fall through to its default.
    JumpIfLocalBound(usize, usize),
    /// Index into the executing chunk's `Chunk::origins`.
    ExpansionOriginBegin(usize),
    ExpansionOriginEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MacroExpansionSite {
    pub ordinal: usize,
    pub explicit_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MacroDef {
    pub params: Vec<String>,
    pub rest_param: Option<String>,
    /// Chunk containing the compiled expander function. Macro definitions are
    /// compile-time declarations, so this closure does not need to be emitted
    /// into or initialized by the unit's entry chunk.
    pub function_chunk: usize,
}

/// Global slot names in slot order, indexed by name. Every global reference
/// the compiler resolves looks several spellings up, and the table holds
/// thousands of names, so lookups go through the index instead of a scan.
/// Slots are append-only.
#[derive(Clone, Debug, Default)]
pub struct GlobalNames {
    names: Vec<String>,
    index: HashMap<String, usize>,
}

impl GlobalNames {
    /// The first slot named `name`, as a front-to-back scan would find.
    pub fn position(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    /// Append a slot named `name` and return it.
    fn push(&mut self, name: String) -> usize {
        let idx = self.names.len();
        self.index.entry(name.clone()).or_insert(idx);
        self.names.push(name);
        idx
    }

    /// Drop every slot from `len` on (rolling back a failed compile).
    pub fn truncate(&mut self, len: usize) {
        if len >= self.names.len() {
            return;
        }
        for name in self.names.drain(len..) {
            if self.index.get(&name).is_some_and(|&idx| idx >= len) {
                self.index.remove(&name);
            }
        }
    }

    /// The slot named `name`, appending one if there is none.
    pub fn intern(&mut self, name: String) -> usize {
        match self.position(&name) {
            Some(idx) => idx,
            None => self.push(name),
        }
    }
}

impl std::ops::Deref for GlobalNames {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.names
    }
}

pub struct MacroCompilerState {
    pub chunks: Vec<Chunk>,
    pub global_symbols: GlobalNames,
}

type MacroEvaluator<'a> = dyn FnMut(
        &MacroDef,
        Vec<Expression>,
        &MacroExpansionSite,
        &mut MacroCompilerState,
    ) -> Result<Expression, String>
    + 'a;

/// Compiler-local module state carried across the segment compilers of one
/// compile unit (see `Compiler::take_module_context`).
#[derive(Debug, Clone)]
pub struct ModuleCompileContext {
    current_module: String,
    module_declared: bool,
    import_aliases: HashMap<String, String>,
    refers: HashMap<String, String>,
    known_namespaces: HashSet<String>,
    next_macro_expansion_ordinal: usize,
}

pub struct Compiler<'a> {
    expressions: Vec<Expression>,
    chunks: Vec<Chunk>,
    scopes: Vec<Scope>,
    current_chunk: usize,
    global_symbols: GlobalNames,
    reactive_namespaces: HashSet<String>,
    derived_bindings: HashMap<String, u32>,
    state_bindings: HashMap<String, u32>,
    /// Qualified declaration names registered by `defscene`. Unlike
    /// `defstate`, these have no reactive node id: reads and writes lower to
    /// host calls that resolve the current pattern at execution time.
    scene_bindings: HashSet<String>,
    next_node_id: u32,
    next_temp_id: u32,
    source_file: Option<PathBuf>,
    source_label: Option<String>,
    /// The module bare global names qualify under: the implicit
    /// `eseq.vanilla` until a `(module …)` header switches it (spec §2).
    current_module: String,
    /// Whether this compile unit has seen a `(module …)` form (one per
    /// file, spec §2 decision 1).
    module_declared: bool,
    /// `(import NAME :as ALIAS)` bindings, per compile unit (spec §2
    /// decision 2): alias → full module name.
    import_aliases: HashMap<String, String>,
    /// `(import NAME :refer (sym …))` bindings: bare symbol → qualified
    /// name it resolves to (spec §3 resolution order).
    refers: HashMap<String, String>,
    /// Namespaces made known by qualified `def` targets in this unit (the
    /// §3 escape hatch may define into a module before it exists).
    known_namespaces: std::collections::HashSet<String>,
    /// Export visibility of modules already evaluated by this VM.
    module_exports: std::rc::Rc<super::modules::ModuleExportRegistry>,
    /// Non-fatal compile diagnostics (visibility references, escape-hatch
    /// defs). Drained by the VM into the diagnostics channel.
    warnings: Vec<String>,
    /// Every named function `def` this unit compiled, by global index, with
    /// its definition header if it has one (`None` clears a header a previous
    /// definition left). Drained by the VM.
    definition_headers: Vec<(usize, Option<super::def_header::DefinitionHeader>)>,
    /// Fatal resolution errors (unknown alias/namespace, malformed module
    /// forms) recorded mid-compile and reported when `compile` finishes.
    errors: Vec<String>,
    /// Globals that existed before this unit (natives, earlier units'
    /// definitions): see [`Self::note_removed_form`].
    initial_global_count: usize,
    /// Globals this unit stores into (`def`, `set!`), by index.
    defined_globals: HashSet<usize>,
    /// Removed legacy names this unit loads as globals, checked when the
    /// unit finishes (a later `def` in the same unit may still define one).
    removed_form_uses: Vec<(&'static str, usize)>,
    /// Shared with the VM until this unit defines a macro (copy on write):
    /// the VM hands its table to the compiler of every segment.
    pub macros: std::rc::Rc<HashMap<String, MacroDef>>,
    macro_evaluator: Option<Box<MacroEvaluator<'a>>>,
    next_macro_expansion_ordinal: usize,
    active_expansion_origin: Option<ExpansionOrigin>,
    compiling_source_origin_payload: bool,
}

fn is_widget_name(name: &str) -> bool {
    matches!(
        name,
        "label"
            | "button"
            | "badge"
            | "slider"
            | "hslider"
            | "vslider"
            | "toggle"
            | "piano-keyboard"
            | "linegraph"
            | "matrix"
            | "knob"
            | "meter"
            | "modulator-curve"
            | "drift-waveform"
            | "family-map"
            | "lfo-curve"
            | "text-input"
            | "select"
            | "v-stack"
            | "h-stack"
            | "wrap"
            | "box"
            | "grid"
            | "tabs"
            | "patcher"
            | "response-curve-editor"
            | "eq8-editor"
            | "scroll"
            | "tree"
            | "xy-pad"
            | "drum-pad"
            | "automation-lane"
            | "curve-lane"
            | "color-picker"
            | "preview"
            | "clip-overview"
    )
}

/// The `:slot value` pairs of a `def-kind` form, in order, and its `:key`
/// (kind-bindings spec §3.1): `None` without `:key` (a created kind). This
/// is the one place the key's shape (at most two names) is checked. A
/// `:key` of names without a `:host` group is view-local
/// ([`KindKey::Local`], any number of plain names; eseq-0l17.62): there is
/// nothing for a host to publish, so Lisp creates the instances. A
/// malformed slot list or key is an error.
pub(crate) fn def_kind_slots<'e>(
    name: &str,
    list: &'e [Expression],
) -> Result<(Vec<(String, &'e Expression)>, Option<KindKey>), CompilerError> {
    let mut slots = Vec::new();
    let mut key_value = None;
    let key_shape = || {
        CompilerError::Message(format!(
            "def-kind {name}: :key expects () (a singleton), (index), (parent index) or ((parent …) index)"
        ))
    };
    for (offset, pair) in list[2..].chunks(2).enumerate() {
        let Expression::Keyword(slot) = strip_source_origin_wrappers(pair[0].clone()) else {
            return Err(CompilerError::Message(format!(
                "def-kind {name}: expected a :slot keyword at position {}",
                offset * 2 + 1
            )));
        };
        let Some(value) = pair.get(1) else {
            return Err(CompilerError::Message(format!(
                "def-kind {name}: missing value for :{slot}"
            )));
        };
        if slot == "key" {
            key_value = Some(value);
        }
        slots.push((slot, value));
    }
    let Some(value) = key_value else {
        return Ok((slots, None));
    };
    let host = slots.iter().any(|(slot, _)| slot == "host");
    let key_name = |name: &Expression| match name {
        Expression::Symbol(name) if name != "nil" => Ok(name.clone()),
        _ => Err(key_shape()),
    };
    let key = match strip_source_origin_wrappers(value.clone()) {
        Expression::List(names) | Expression::QuoteList(names) if !host && !names.is_empty() => {
            let names = names
                .iter()
                .map(|name| key_name(&strip_source_origin_wrappers(name.clone())))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| {
                    CompilerError::Message(format!(
                        "def-kind {name}: a view-local :key (no :host) is a list of names"
                    ))
                })?;
            if let Some(duplicate) = first_duplicate(&names) {
                return Err(CompilerError::Message(format!(
                    "def-kind {name}: :key names {duplicate} twice"
                )));
            }
            KindKey::Local { names }
        }
        Expression::List(names) | Expression::QuoteList(names) => match names.as_slice() {
            [] => KindKey::Singleton,
            [index] => KindKey::Indexed {
                index: key_name(index)?,
            },
            [parent, index] => {
                let parents = match strip_source_origin_wrappers(parent.clone()) {
                    // `((p1 p2 …) index)`: under any of several kinds.
                    Expression::List(parents) | Expression::QuoteList(parents)
                        if !parents.is_empty() =>
                    {
                        parents
                            .iter()
                            .map(|parent| key_name(&strip_source_origin_wrappers(parent.clone())))
                            .collect::<Result<Vec<_>, _>>()?
                    }
                    parent => vec![key_name(&parent)?],
                };
                if let Some(duplicate) = first_duplicate(&parents) {
                    return Err(CompilerError::Message(format!(
                        "def-kind {name}: :key names parent {duplicate} twice"
                    )));
                }
                KindKey::Under {
                    parents,
                    index: key_name(index)?,
                }
            }
            _ => return Err(key_shape()),
        },
        Expression::Symbol(nil) if nil == "nil" => KindKey::Singleton,
        _ => return Err(key_shape()),
    };
    Ok((slots, Some(key)))
}

/// The first name `names` holds twice, if any (a `:key`'s parent list).
pub(crate) fn first_duplicate(names: &[String]) -> Option<&str> {
    names
        .iter()
        .enumerate()
        .find(|(at, name)| names[..*at].contains(name))
        .map(|(_, name)| name.as_str())
}

/// The entries of a def-kind field group (`:host`, `:state`), free of
/// source-origin wrappers at every level; `None` for anything but a list
/// (or nil, no entries).
fn def_kind_entries(value: &Expression) -> Option<Vec<Expression>> {
    match strip_source_origin_wrappers(value.clone()) {
        Expression::List(items) | Expression::QuoteList(items) => Some(items),
        Expression::Symbol(symbol) if symbol == "nil" => Some(Vec::new()),
        _ => None,
    }
}

/// A singleton or index-keyed kind binds its name (to the instance, to the
/// constructor `(name i)`), so a name that is a widget constructor (a
/// built-in widget, or a `defwidget` already registered) would shadow the
/// widget in the defining module, and source annotation, which adds widget
/// source props to every call whose head is a widget name, broke
/// `(knob 0)` with "takes one non-negative integer" (eseq-0l17.24). The
/// error, if any; a parent-keyed kind binds nothing and may take any name.
/// `def-kind` runs the same check again ([`crate::vm::VM`]'s
/// `__def-keyed-kind`) for a `defwidget` earlier in the same unit, which
/// registers only when it runs.
pub(crate) fn kind_name_widget_collision(name: &str, key: &KindKey) -> Option<String> {
    if !matches!(
        key,
        KindKey::Singleton | KindKey::Indexed { .. } | KindKey::Local { .. }
    ) {
        return None;
    }
    let what = if crate::widgets::is_builtin_widget_name(name) {
        "a built-in widget"
    } else if crate::widget_render::sdf_widget::sdf_widget_def(name).is_some() {
        "a defwidget"
    } else {
        return None;
    };
    Some(format!(
        "def-kind {name}: '{name}' is {what}; a :key () or :key (index) kind binds its name \
         (as does a view-local kind), which would shadow the widget (and `({name} …)` calls get widget source props); \
         rename the kind"
    ))
}

/// A declared field may not reuse a built-in field of its kind's instances
/// (`key` on a keyed kind, `owner` on a created one; eseq-0l17.60). The
/// schema check (`InstanceKindSchema::validate`) rejects the same at run
/// time; failing the compile names the field before anything runs.
fn check_def_kind_field_name(
    kind: &str,
    slot: &str,
    field: &str,
    key: &KindKey,
) -> Result<(), CompilerError> {
    if crate::vm::builtin_fields_for(key).contains(&field) {
        return Err(CompilerError::Message(crate::vm::builtin_field_message(
            kind, slot, field, key,
        )));
    }
    Ok(())
}

/// Compile-time check of a typed field entry's type (kind-bindings spec
/// §3.3); `KindField::from_entry` parses the same data at runtime. `ty` is
/// already free of source-origin wrappers.
fn check_def_kind_field_type(ty: &Expression) -> Result<(), String> {
    use crate::vm::{FIELD_TYPES_HINT, FieldType};
    match ty {
        Expression::Keyword(name) => FieldType::from_keyword(name)
            .map(drop)
            .ok_or_else(|| format!("unknown field type :{name}; {FIELD_TYPES_HINT}")),
        Expression::Symbol(name) if !matches!(name.as_str(), "nil" | "true" | "false") => Ok(()),
        Expression::List(items) => match items.as_slice() {
            [Expression::Symbol(head), inner] if head == "list-of" => {
                check_def_kind_field_type(inner)
            }
            _ => Err(format!("invalid field type; {FIELD_TYPES_HINT}")),
        },
        _ => Err(format!("invalid field type; {FIELD_TYPES_HINT}")),
    }
}

fn extract_function_definition(
    list: &[Expression],
) -> Option<(Option<String>, Vec<Expression>, Vec<Expression>)> {
    match (list.first(), list.get(1), list.get(2)) {
        (
            Some(Expression::Symbol(s)),
            Some(Expression::Symbol(name)),
            Some(Expression::List(args)),
        ) if s == "def" && list.len() >= 4 => {
            Some((Some(name.to_string()), args.clone(), list[3..].to_vec()))
        }
        (Some(Expression::Symbol(s)), Some(Expression::List(args)), _)
            if s == "lambda" && list.len() >= 3 =>
        {
            Some((None, args.clone(), list[2..].to_vec()))
        }
        _ => None,
    }
}

/// A function argument list split at its lambda-list markers. `None` from
/// [`parse_lambda_list`] means a plain fixed-arity list.
struct ParsedLambdaList {
    /// Symbols or map-destructuring patterns, as in a fixed-arity list.
    required: Vec<Expression>,
    optional: Vec<(String, Option<Expression>)>,
    rest: Option<String>,
    keys: Vec<(String, Option<Expression>)>,
    allow_other_keys: bool,
}

/// Splits `(a b &optional c (d 10) &rest more &key size (color :white)
/// &allow-other-keys)`. Markers must appear in that order, each at most
/// once; an optional or key parameter is `name` or `(name default)`.
fn parse_lambda_list(
    function: Option<&str>,
    args: &[Expression],
) -> Result<Option<ParsedLambdaList>, CompilerError> {
    let is_marker = |arg: &Expression| matches!(arg, Expression::Symbol(s) if s.starts_with('&'));
    if !args.iter().any(is_marker) {
        return Ok(None);
    }
    let function = function.unwrap_or("lambda");
    let error = |message: String| CompilerError::Message(format!("{function}: {message}"));
    #[derive(PartialEq, PartialOrd, Clone, Copy)]
    enum Section {
        Required,
        Optional,
        Rest,
        Key,
        AllowOtherKeys,
    }
    let mut parsed = ParsedLambdaList {
        required: Vec::new(),
        optional: Vec::new(),
        rest: None,
        keys: Vec::new(),
        allow_other_keys: false,
    };
    let mut section = Section::Required;
    let mut saw_optional = false;
    let mut names = HashSet::new();
    let mut add_name = |name: &str| {
        if names.insert(name.to_string()) {
            Ok(())
        } else {
            Err(error(format!("parameter `{name}` appears twice")))
        }
    };
    let defaulted = |arg: &Expression| -> Result<(String, Option<Expression>), CompilerError> {
        match arg {
            Expression::Symbol(name) => Ok((name.clone(), None)),
            Expression::List(items) => match items.as_slice() {
                [Expression::Symbol(name)] => Ok((name.clone(), None)),
                [Expression::Symbol(name), default] => Ok((name.clone(), Some(default.clone()))),
                _ => Err(error(
                    "an optional or key parameter is `name` or `(name default)`".to_string(),
                )),
            },
            _ => Err(error("invalid parameter".to_string())),
        }
    };
    for arg in args {
        if let Expression::Symbol(marker) = arg
            && marker.starts_with('&')
        {
            let next = match marker.as_str() {
                "&optional" => Section::Optional,
                "&rest" => Section::Rest,
                "&key" => Section::Key,
                "&allow-other-keys" => Section::AllowOtherKeys,
                _ => {
                    return Err(error(format!(
                        "unknown lambda-list marker `{marker}`; use &optional, &rest, &key or &allow-other-keys"
                    )));
                }
            };
            if next <= section {
                return Err(error(format!(
                    "`{marker}` out of order; the order is required &optional &rest &key &allow-other-keys"
                )));
            }
            saw_optional |= next == Section::Optional;
            if next == Section::Key && saw_optional {
                return Err(error(
                    "&optional and &key together are ambiguous; use &key".to_string(),
                ));
            }
            if section == Section::Rest && parsed.rest.is_none() {
                return Err(error("&rest needs a parameter name".to_string()));
            }
            if next == Section::AllowOtherKeys {
                if section != Section::Key {
                    return Err(error("&allow-other-keys must follow &key".to_string()));
                }
                parsed.allow_other_keys = true;
            }
            section = next;
            continue;
        }
        match section {
            Section::Required => {
                let mut bound = Vec::new();
                collect_pattern_symbols(arg, &mut bound);
                for name in &bound {
                    add_name(name)?;
                }
                parsed.required.push(arg.clone());
            }
            Section::Optional => {
                let (name, default) = defaulted(arg)?;
                add_name(&name)?;
                parsed.optional.push((name, default));
            }
            Section::Rest => {
                let Expression::Symbol(name) = arg else {
                    return Err(error("&rest takes one parameter name".to_string()));
                };
                if parsed.rest.is_some() {
                    return Err(error("&rest takes one parameter name".to_string()));
                }
                add_name(name)?;
                parsed.rest = Some(name.clone());
            }
            Section::Key => {
                let (name, default) = defaulted(arg)?;
                add_name(&name)?;
                parsed.keys.push((name, default));
            }
            Section::AllowOtherKeys => {
                return Err(error("nothing may follow &allow-other-keys".to_string()));
            }
        }
    }
    if section == Section::Rest && parsed.rest.is_none() {
        return Err(error("&rest needs a parameter name".to_string()));
    }
    Ok(Some(parsed))
}

/// A `defmacro` argument list: plain names, optionally ending in `&rest
/// name`.
fn parse_macro_params(
    name: &str,
    args: &[Expression],
) -> Result<(Vec<String>, Option<String>), CompilerError> {
    let error = |message: &str| CompilerError::Message(format!("{name}: {message}"));
    let parsed = parse_lambda_list(Some(name), args)?;
    let (required, rest) = match parsed {
        Some(parsed) => {
            if !parsed.optional.is_empty() || !parsed.keys.is_empty() || parsed.allow_other_keys {
                return Err(error("macros take &rest only"));
            }
            (parsed.required, parsed.rest)
        }
        None => (args.to_vec(), None),
    };
    let mut names = HashSet::new();
    let mut params = Vec::with_capacity(required.len());
    for param in required {
        let Expression::Symbol(param) = param else {
            return Err(error("macros take &rest only; a parameter must be a name"));
        };
        if !names.insert(param.clone()) {
            return Err(error(&format!("parameter `{param}` appears twice")));
        }
        params.push(param);
    }
    Ok((params, rest))
}

/// The first of `names` that `expression` reads (a bare symbol or the head
/// of a dotted one), quoted data excluded. Conservative: an inner binding of
/// the same name still counts.
fn first_symbol_read<'a>(expression: &Expression, names: &[&'a str]) -> Option<&'a str> {
    match expression {
        Expression::Symbol(symbol) => {
            let head = symbol.split('.').next().unwrap_or(symbol);
            names
                .iter()
                .copied()
                .find(|name| *name == symbol || *name == head)
        }
        Expression::List(items)
            if matches!(items.first(), Some(Expression::Symbol(head)) if head == "quote") =>
        {
            None
        }
        Expression::List(items) => items.iter().find_map(|item| first_symbol_read(item, names)),
        Expression::Quasiquote(inner)
        | Expression::Unquote(inner)
        | Expression::UnquoteSplicing(inner) => first_symbol_read(inner, names),
        _ => None,
    }
}

/// Forms whose second element is the name being defined rather than a value
/// read, for the shipped-body scene lowering.
const DEFINITION_NAME_FORMS: &[&str] = &[
    "def",
    "def-accumulator",
    "def-node",
    "def-process",
    "defchan",
    "defcustom",
    "defmacro",
    "defscene",
    "defstate",
];

fn collect_pattern_symbols(pattern: &Expression, symbols: &mut Vec<String>) {
    match pattern {
        Expression::Symbol(name) => symbols.push(name.clone()),
        Expression::List(items) => {
            for item in items {
                collect_pattern_symbols(item, symbols);
            }
        }
        _ => {}
    }
}

/// `(if cond then [else])` parts, borrowed; a missing else is `None` (nil).
fn extract_if_statement(
    list: &[Expression],
) -> Option<(&Expression, &Expression, Option<&Expression>)> {
    match list {
        [Expression::Symbol(s), condition, then_body, rest @ ..] if s == "if" => {
            Some((condition, then_body, rest.first()))
        }
        _ => None,
    }
}

fn extract_match_statement(
    list: &[Expression],
) -> Option<(
    Expression,
    Vec<(Expression, Expression)>,
    Option<Expression>,
)> {
    let (Some(Expression::Symbol(s)), Some(value)) = (list.first(), list.get(1)) else {
        return None;
    };
    if s != "match" || list.len() < 4 {
        return None;
    }

    let mut branches = Vec::new();
    let mut default = None;
    let mut idx = 2;
    while idx + 1 < list.len() {
        let pattern = list[idx].clone();
        let body = list[idx + 1].clone();
        if matches!(&pattern, Expression::Symbol(sym) if sym == "_") {
            default = Some(body);
            break;
        }
        branches.push((pattern, body));
        idx += 2;
    }

    Some((value.clone(), branches, default))
}

fn extract_boolean_chain<'a>(list: &'a [Expression], name: &str) -> Option<&'a [Expression]> {
    let Some(Expression::Symbol(symbol)) = list.first() else {
        return None;
    };
    (symbol == name).then_some(&list[1..])
}

fn extract_zip_sources(source: &Expression) -> Option<Vec<Expression>> {
    let Expression::List(items) = source else {
        return None;
    };
    let Some(Expression::Symbol(name)) = items.first() else {
        return None;
    };
    (name == "zip").then(|| items[1..].to_vec())
}

/// Macro calls carry source-origin wrappers while they execute in the authoring VM so
/// diagnostics can point back to the call site. Expanded forms captured as data run in a
/// different VM, where those offsets and the authoring revision have no meaning and must not
/// become part of the serialized expansion residue.
fn strip_source_origin_wrappers(expression: Expression) -> Expression {
    match expression {
        Expression::List(mut items) => {
            let is_source_origin = matches!(
                items.as_slice(),
                [Expression::Symbol(name), Expression::Number(_), Expression::Number(_), Expression::String(_), _]
                    if name == SOURCE_ORIGIN_NATIVE
            );
            if is_source_origin {
                return strip_source_origin_wrappers(items.pop().expect("matched wrapper payload"));
            }
            Expression::List(
                items
                    .into_iter()
                    .map(strip_source_origin_wrappers)
                    .collect(),
            )
        }
        Expression::QuoteList(items) => Expression::QuoteList(
            items
                .into_iter()
                .map(strip_source_origin_wrappers)
                .collect(),
        ),
        Expression::Quasiquote(inner) => {
            Expression::Quasiquote(Box::new(strip_source_origin_wrappers(*inner)))
        }
        Expression::Unquote(inner) => {
            Expression::Unquote(Box::new(strip_source_origin_wrappers(*inner)))
        }
        Expression::UnquoteSplicing(inner) => {
            Expression::UnquoteSplicing(Box::new(strip_source_origin_wrappers(*inner)))
        }
        other => other,
    }
}

/// True when `expression` still carries a source-origin wrapper anywhere inside it, so the
/// capture paths that quote an unexpanded form can skip cloning when there is nothing to strip.
fn contains_source_origin_wrapper(expression: &Expression) -> bool {
    match expression {
        Expression::List(items) => {
            let is_source_origin = matches!(
                items.as_slice(),
                [Expression::Symbol(name), Expression::Number(_), Expression::Number(_), Expression::String(_), _]
                    if name == SOURCE_ORIGIN_NATIVE
            );
            is_source_origin || items.iter().any(contains_source_origin_wrapper)
        }
        Expression::QuoteList(items) => items.iter().any(contains_source_origin_wrapper),
        Expression::Quasiquote(inner)
        | Expression::Unquote(inner)
        | Expression::UnquoteSplicing(inner) => contains_source_origin_wrapper(inner),
        _ => false,
    }
}

impl<'a> Compiler<'a> {
    pub fn new(expressions: Vec<Expression>) -> Self {
        Compiler {
            expressions,
            chunks: vec![],
            scopes: vec![],
            current_chunk: 0,
            global_symbols: GlobalNames::default(),
            reactive_namespaces: HashSet::new(),
            derived_bindings: HashMap::new(),
            state_bindings: HashMap::new(),
            scene_bindings: HashSet::new(),
            next_node_id: 0,
            next_temp_id: 0,
            source_file: None,
            source_label: None,
            current_module: super::modules::IMPLICIT_MODULE.to_string(),
            module_declared: false,
            import_aliases: HashMap::new(),
            refers: HashMap::new(),
            known_namespaces: std::collections::HashSet::new(),
            module_exports: Default::default(),
            warnings: Vec::new(),
            definition_headers: Vec::new(),
            errors: Vec::new(),
            initial_global_count: 0,
            defined_globals: HashSet::new(),
            removed_form_uses: Vec::new(),
            macros: Default::default(),
            macro_evaluator: None,
            next_macro_expansion_ordinal: 0,
            active_expansion_origin: None,
            compiling_source_origin_payload: false,
        }
    }

    /// For REPL/eval_str: start with existing chunks and global symbol table
    /// so new code compiles against the same indices.
    pub fn new_repl(
        expressions: Vec<Expression>,
        existing_chunks: Vec<Chunk>,
        existing_global_names: GlobalNames,
        reactive_namespaces: HashSet<String>,
        derived_bindings: HashMap<String, u32>,
        state_bindings: HashMap<String, u32>,
        scene_bindings: HashSet<String>,
        next_node_id: u32,
        macros: std::rc::Rc<HashMap<String, MacroDef>>,
        source_file: Option<PathBuf>,
        source_label: Option<String>,
    ) -> Self {
        let existing_global_names_len = existing_global_names.len();
        Compiler {
            expressions,
            chunks: existing_chunks,
            scopes: vec![],
            current_chunk: 0,
            global_symbols: existing_global_names,
            reactive_namespaces,
            derived_bindings,
            state_bindings,
            scene_bindings,
            next_node_id,
            next_temp_id: 0,
            source_file,
            source_label,
            current_module: super::modules::IMPLICIT_MODULE.to_string(),
            module_declared: false,
            import_aliases: HashMap::new(),
            refers: HashMap::new(),
            known_namespaces: std::collections::HashSet::new(),
            module_exports: Default::default(),
            warnings: Vec::new(),
            definition_headers: Vec::new(),
            errors: Vec::new(),
            initial_global_count: existing_global_names_len,
            defined_globals: HashSet::new(),
            removed_form_uses: Vec::new(),
            macros,
            macro_evaluator: None,
            next_macro_expansion_ordinal: 0,
            active_expansion_origin: None,
            compiling_source_origin_payload: false,
        }
    }

    pub fn set_macro_evaluator(
        &mut self,
        evaluator: impl FnMut(
                &MacroDef,
                Vec<Expression>,
                &MacroExpansionSite,
                &mut MacroCompilerState,
            ) -> Result<Expression, String>
            + 'a,
    ) {
        self.macro_evaluator = Some(Box::new(evaluator));
    }

    /// The compiler-local module state a compile unit accumulates as its
    /// top-level forms are walked: the `(module …)` declaration, `:as` /
    /// `:refer` bindings and the namespaces made known so far. When the VM
    /// splits a unit at top-level `import` boundaries (spec §4: import's
    /// compile-time half) each continuation segment gets a fresh compiler
    /// re-seeded from the VM, and this context is what threads the unit's
    /// module identity across those segment compilers.
    pub fn take_module_context(&mut self) -> ModuleCompileContext {
        ModuleCompileContext {
            current_module: std::mem::replace(
                &mut self.current_module,
                super::modules::IMPLICIT_MODULE.to_string(),
            ),
            module_declared: self.module_declared,
            import_aliases: std::mem::take(&mut self.import_aliases),
            refers: std::mem::take(&mut self.refers),
            known_namespaces: std::mem::take(&mut self.known_namespaces),
            next_macro_expansion_ordinal: self.next_macro_expansion_ordinal,
        }
    }

    pub fn set_module_context(&mut self, context: ModuleCompileContext) {
        self.current_module = context.current_module;
        self.module_declared = context.module_declared;
        self.import_aliases = context.import_aliases;
        self.refers = context.refers;
        self.known_namespaces = context.known_namespaces;
        self.next_macro_expansion_ordinal = context.next_macro_expansion_ordinal;
    }

    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    pub fn take_definition_headers(
        &mut self,
    ) -> Vec<(usize, Option<super::def_header::DefinitionHeader>)> {
        std::mem::take(&mut self.definition_headers)
    }

    pub fn set_module_exports(&mut self, exports: std::rc::Rc<super::modules::ModuleExportRegistry>) {
        self.module_exports = exports;
    }

    /// Validate `:refer` contracts after the import segment has executed and
    /// therefore made the imported module's export set available.
    pub fn validate_refers(
        &self,
        exports: &super::modules::ModuleExportRegistry,
    ) -> Result<(), String> {
        for (bare, qualified) in &self.refers {
            let Some((module, name)) = super::modules::split_qualified(qualified) else {
                continue;
            };
            if super::modules::exported_from(exports, module, name) == Some(false) {
                return Err(format!(
                    "import {module}: cannot :refer non-exported symbol '{bare}'"
                ));
            }
        }
        Ok(())
    }

    /// Whether a loaded module keeps `base` to itself. A module this unit has
    /// not seen loaded has no export set to consult (export spec §3 load-order
    /// interaction), so visibility checking is skipped.
    fn hidden_by(&self, module: &str, base: &str) -> bool {
        super::modules::exported_from(&self.module_exports, module, base)
            .is_some_and(|exported| !exported)
    }

    pub fn macros(&self) -> &HashMap<String, MacroDef> {
        &self.macros
    }

    fn alloc_temp_symbol(&mut self, prefix: &str) -> String {
        let symbol = format!("__eseq_{}_{}", prefix, self.next_temp_id);
        self.next_temp_id += 1;
        symbol
    }

    /// Namespace-aware macro lookup (spec §3): qualified names rewrite
    /// through import aliases then hit the table exactly (with a flat
    /// fallback for legacy hand-rolled keys); bare names prefer the
    /// current module, then `:refer`s, then the flat table.
    pub fn lookup_macro(&self, name: &str) -> Option<&MacroDef> {
        if let Some((ns, base)) = super::modules::split_qualified(name) {
            let full_ns = self
                .import_aliases
                .get(ns)
                .map(String::as_str)
                .unwrap_or(ns);
            return self
                .macros
                .get(&super::modules::qualify(full_ns, base))
                .or_else(|| self.macros.get(name));
        }
        self.macros
            .get(&super::modules::qualify(&self.current_module, name))
            .or_else(|| {
                self.refers
                    .get(name)
                    .and_then(|qualified| self.macros.get(qualified))
            })
            .or_else(|| self.macros.get(name))
    }

    pub fn expand_macros(
        &mut self,
        expr: &Expression,
        depth: usize,
    ) -> Result<Expression, CompilerError> {
        if depth > 100 {
            return Ok(expr.clone());
        }
        match expr {
            Expression::List(items) if !items.is_empty() => {
                if let Expression::Symbol(name) = &items[0] {
                    // Module directives and `quote` carry syntactic symbol
                    // lists (e.g. `:refer (widget-a macro-b)`), never macro
                    // invocations; expanding them breaks module reloads once
                    // any referred widget or macro is already defined.
                    if matches!(name.as_str(), "module" | "export" | "import" | "quote") {
                        return Ok(expr.clone());
                    }
                    if let Some(mac) = self.lookup_macro(name).cloned() {
                        let args = &items[1..];
                        let arity_matches = match &mac.rest_param {
                            Some(_) => args.len() >= mac.params.len(),
                            None => args.len() == mac.params.len(),
                        };
                        if arity_matches {
                            let site = MacroExpansionSite {
                                ordinal: self.next_macro_expansion_ordinal,
                                explicit_key: args.windows(2).find_map(|pair| match pair {
                                    [Expression::Keyword(key), value] if key == "key" => {
                                        Some(crate::parser::format_expression(value))
                                    }
                                    _ => None,
                                }),
                            };
                            self.next_macro_expansion_ordinal += 1;
                            let mut state = MacroCompilerState {
                                chunks: std::mem::take(&mut self.chunks),
                                global_symbols: std::mem::take(&mut self.global_symbols),
                            };
                            let expansion = match self.macro_evaluator.as_mut() {
                                Some(evaluator) => evaluator(&mac, args.to_vec(), &site, &mut state)
                                    .map_err(|message| {
                                        CompilerError::Message(format!(
                                            "error expanding macro `{name}`: {message}"
                                        ))
                                    }),
                                None => Err(CompilerError::Message(format!(
                                    "cannot expand procedural macro `{name}` without a VM evaluator"
                                ))),
                            };
                            self.chunks = state.chunks;
                            self.global_symbols = state.global_symbols;
                            return self.expand_macros(&expansion?, depth + 1);
                        }
                    }
                }
                let mut expanded = Vec::with_capacity(items.len());
                for item in items {
                    expanded.push(self.expand_macros(item, depth + 1)?);
                }
                Ok(Expression::List(expanded))
            }
            _ => Ok(expr.clone()),
        }
    }

    fn desugar_pattern_binding(
        &mut self,
        pattern: &Expression,
        value: Expression,
        inner: Expression,
    ) -> Result<Expression, CompilerError> {
        match pattern {
            Expression::Symbol(_) => Ok(Expression::List(vec![
                Expression::List(vec![
                    Expression::Symbol("lambda".to_string()),
                    Expression::List(vec![pattern.clone()]),
                    inner,
                ]),
                value,
            ])),
            Expression::List(fields) => {
                let temp_symbol = self.alloc_temp_symbol("destructure");
                let mut nested = inner;
                for field in fields.iter().rev() {
                    let Expression::Symbol(name) = field else {
                        return Err(CompilerError::InvalidArg);
                    };
                    nested = self.desugar_pattern_binding(
                        &Expression::Symbol(name.clone()),
                        Expression::List(vec![
                            Expression::Symbol("get".to_string()),
                            Expression::Symbol(temp_symbol.clone()),
                            Expression::Keyword(name.clone()),
                        ]),
                        nested,
                    )?;
                }
                Ok(Expression::List(vec![
                    Expression::List(vec![
                        Expression::Symbol("lambda".to_string()),
                        Expression::List(vec![Expression::Symbol(temp_symbol)]),
                        nested,
                    ]),
                    value,
                ]))
            }
            _ => Err(CompilerError::InvalidArg),
        }
    }

    fn desugar_threading(
        &self,
        initial: &Expression,
        stages: &[Expression],
        thread_last: bool,
    ) -> Result<Expression, CompilerError> {
        stages
            .iter()
            .try_fold(initial.clone(), |acc, stage| match stage {
                Expression::Symbol(name) => Ok(Expression::List(vec![
                    Expression::Symbol(name.clone()),
                    acc,
                ])),
                Expression::List(items) if !items.is_empty() => {
                    let mut rewritten = items.clone();
                    let insert_idx = if thread_last { rewritten.len() } else { 1 };
                    rewritten.insert(insert_idx, acc);
                    Ok(Expression::List(rewritten))
                }
                _ => Err(CompilerError::InvalidArg),
            })
    }

    fn desugar_and(&mut self, exprs: &[Expression]) -> Result<Expression, CompilerError> {
        if exprs.is_empty() {
            return Ok(Expression::Symbol("true".to_string()));
        }
        if exprs.len() == 1 {
            return Ok(exprs[0].clone());
        }

        let first = exprs[0].clone();
        let temp = self.alloc_temp_symbol("and");
        let rest = self.desugar_and(&exprs[1..])?;
        Ok(Expression::List(vec![
            Expression::Symbol("let".to_string()),
            Expression::List(vec![Expression::List(vec![
                Expression::Symbol(temp.clone()),
                first,
            ])]),
            Expression::List(vec![
                Expression::Symbol("if".to_string()),
                Expression::Symbol(temp.clone()),
                rest,
                Expression::Symbol(temp),
            ]),
        ]))
    }

    fn desugar_or(&mut self, exprs: &[Expression]) -> Result<Expression, CompilerError> {
        if exprs.is_empty() {
            return Ok(Expression::Symbol("nil".to_string()));
        }
        if exprs.len() == 1 {
            return Ok(exprs[0].clone());
        }

        let first = exprs[0].clone();
        let temp = self.alloc_temp_symbol("or");
        let rest = self.desugar_or(&exprs[1..])?;
        Ok(Expression::List(vec![
            Expression::Symbol("let".to_string()),
            Expression::List(vec![Expression::List(vec![
                Expression::Symbol(temp.clone()),
                first,
            ])]),
            Expression::List(vec![
                Expression::Symbol("if".to_string()),
                Expression::Symbol(temp.clone()),
                Expression::Symbol(temp),
                rest,
            ]),
        ]))
    }

    fn compile_expanded_quoted_expression(
        &mut self,
        expression: &Expression,
    ) -> Result<(), CompilerError> {
        let expanded = self.expand_macros(expression, 0)?;
        let residue = strip_source_origin_wrappers(expanded);
        self.compile_quoted_expression(&residue)
    }

    fn compile_expanded_quoted_expression_preserving_quotes(
        &mut self,
        expression: &Expression,
    ) -> Result<(), CompilerError> {
        let expanded = self.expand_macros(expression, 0)?;
        let residue = strip_source_origin_wrappers(expanded);
        self.compile_quoted_expression_preserving_quotes(&residue)
    }

    /// Expand a scheduler-bound body and lower free `defscene` references to
    /// explicit by-name reads before quoting it as source data. The scheduler
    /// compiler has its own declaration environment, so retaining a bare
    /// authoring symbol here would either capture the declaration default or
    /// fail to resolve after the body crosses the VM boundary.
    fn compile_expanded_shipped_expression(
        &mut self,
        expression: &Expression,
        preserve_quotes: bool,
    ) -> Result<(), CompilerError> {
        let expanded = self.expand_macros(expression, 0)?;
        let residue = strip_source_origin_wrappers(expanded);
        // Nothing to lower until a `defscene` is in scope, and the vast
        // majority of shipped bodies are in that state; skip the rebuild.
        let lowered = if self.scene_bindings.is_empty() {
            residue
        } else {
            self.lower_scene_references_for_shipping(&residue, &[])
        };
        if preserve_quotes {
            self.compile_quoted_expression_preserving_quotes(&lowered)
        } else {
            self.compile_quoted_expression(&lowered)
        }
    }

    fn lower_scene_references_for_shipping(
        &self,
        expression: &Expression,
        bound: &[String],
    ) -> Expression {
        let lower = |expression: &Expression, bound: &[String]| {
            self.lower_scene_references_for_shipping(expression, bound)
        };
        match expression {
            Expression::Symbol(name) if !bound.iter().any(|local| local == name) => {
                match self.scene_binding_for(name) {
                    Some(key) => Expression::List(vec![
                        Expression::Symbol("__defscene-resolve".to_string()),
                        Expression::String(key),
                    ]),
                    None => expression.clone(),
                }
            }
            // Quoted symbols are literal data, not free reads. This includes
            // explicit quote forms produced by macros as well as parser quote
            // variants.
            Expression::List(items)
                if matches!(items.first(), Some(Expression::Symbol(name)) if name == "quote") =>
            {
                expression.clone()
            }
            // The list spelling of `` ` ``: its template is data, but its
            // unquoted holes are still free reads that must lower.
            Expression::List(items)
                if items.len() == 2
                    && matches!(items.first(), Some(Expression::Symbol(name)) if name == "quasiquote") =>
            {
                Expression::List(vec![
                    items[0].clone(),
                    self.lower_scene_references_inside_quasiquote(&items[1], bound, 1),
                ])
            }
            Expression::List(items)
                if matches!(items.first(), Some(Expression::Symbol(name)) if name == "lambda")
                    && matches!(items.get(1), Some(Expression::List(_))) =>
            {
                let Expression::List(params) = &items[1] else {
                    unreachable!()
                };
                let (params, body_bound) = self.lower_scene_references_in_params(params, bound);
                let mut lowered = vec![items[0].clone(), params];
                lowered.extend(items[2..].iter().map(|body| lower(body, &body_bound)));
                Expression::List(lowered)
            }
            // `let` is sequential (let*): each initializer can see the
            // preceding bindings, while the body sees all of them.
            Expression::List(items)
                if matches!(items.first(), Some(Expression::Symbol(name)) if name == "let")
                    && matches!(items.get(1), Some(Expression::List(_))) =>
            {
                let Expression::List(bindings) = &items[1] else {
                    unreachable!()
                };
                let mut body_bound = bound.to_vec();
                let lowered_bindings = bindings
                    .iter()
                    .map(|binding| match binding {
                        Expression::List(pair) if pair.len() == 2 => {
                            let lowered_value = lower(&pair[1], &body_bound);
                            collect_pattern_symbols(&pair[0], &mut body_bound);
                            Expression::List(vec![pair[0].clone(), lowered_value])
                        }
                        _ => lower(binding, &body_bound),
                    })
                    .collect();
                let mut lowered = vec![items[0].clone(), Expression::List(lowered_bindings)];
                lowered.extend(items[2..].iter().map(|body| lower(body, &body_bound)));
                Expression::List(lowered)
            }
            // `(def f (args...) body...)` is the language's named-function
            // form. Its argument names shadow scene declarations just like
            // lambda parameters do.
            Expression::List(items)
                if matches!(items.first(), Some(Expression::Symbol(name)) if name == "def")
                    && matches!(items.get(1), Some(Expression::Symbol(_)))
                    && matches!(items.get(2), Some(Expression::List(_))) =>
            {
                let Expression::List(params) = &items[2] else {
                    unreachable!()
                };
                let (params, body_bound) = self.lower_scene_references_in_params(params, bound);
                let mut lowered = vec![items[0].clone(), items[1].clone(), params];
                lowered.extend(items[3..].iter().map(|body| lower(body, &body_bound)));
                Expression::List(lowered)
            }
            // A scene write ships as the by-name setter. Lowering the target
            // as a read would emit `(set! (__defscene-resolve …) …)`, which is
            // not an assignment target the scheduler compiler accepts.
            Expression::List(items)
                if items.len() == 3
                    && matches!(items.first(), Some(Expression::Symbol(name)) if name == "set!") =>
            {
                let value = lower(&items[2], bound);
                match &items[1] {
                    Expression::Symbol(name) if !bound.iter().any(|local| local == name) => {
                        match self.scene_binding_for(name) {
                            Some(key) => Expression::List(vec![
                                Expression::Symbol("__defscene-set".to_string()),
                                Expression::String(key),
                                value,
                            ]),
                            None => {
                                Expression::List(vec![items[0].clone(), items[1].clone(), value])
                            }
                        }
                    }
                    target => Expression::List(vec![items[0].clone(), lower(target, bound), value]),
                }
            }
            // Definition forms name what they define; that symbol is a binding
            // occurrence, not a free read. (The `def` arm above already covers
            // the named-function shape, which additionally binds parameters.)
            Expression::List(items)
                if items.len() >= 2
                    && matches!(items.first(), Some(Expression::Symbol(name))
                        if DEFINITION_NAME_FORMS.contains(&name.as_str()))
                    && matches!(items.get(1), Some(Expression::Symbol(_))) =>
            {
                let mut lowered = items[..2].to_vec();
                lowered.extend(items[2..].iter().map(|item| lower(item, bound)));
                Expression::List(lowered)
            }
            Expression::List(items) => {
                Expression::List(items.iter().map(|item| lower(item, bound)).collect())
            }
            Expression::QuoteList(_) | Expression::QuoteSymbol(_) => expression.clone(),
            Expression::Quasiquote(inner) => Expression::Quasiquote(Box::new(
                self.lower_scene_references_inside_quasiquote(inner, bound, 1),
            )),
            Expression::Unquote(inner) => Expression::Unquote(Box::new(lower(inner, bound))),
            Expression::UnquoteSplicing(inner) => {
                Expression::UnquoteSplicing(Box::new(lower(inner, bound)))
            }
            _ => expression.clone(),
        }
    }

    /// Lowers an argument list's default expressions, each seeing only the
    /// parameters before it, and returns the list with every name it binds
    /// (for the body).
    fn lower_scene_references_in_params(
        &self,
        params: &[Expression],
        bound: &[String],
    ) -> (Expression, Vec<String>) {
        let mut body_bound = bound.to_vec();
        let mut after_marker = false;
        let mut lowered = Vec::with_capacity(params.len());
        for param in params {
            match param {
                Expression::Symbol(name) if name.starts_with('&') => after_marker = true,
                Expression::List(items) if after_marker => {
                    if let [name, default] = items.as_slice() {
                        let default =
                            self.lower_scene_references_for_shipping(default, &body_bound);
                        lowered.push(Expression::List(vec![name.clone(), default]));
                    } else {
                        lowered.push(param.clone());
                    }
                    if let Some(Expression::Symbol(name)) = items.first() {
                        body_bound.push(name.clone());
                    }
                    continue;
                }
                _ => collect_pattern_symbols(param, &mut body_bound),
            }
            lowered.push(param.clone());
        }
        (Expression::List(lowered), body_bound)
    }

    /// Descend a quasiquoted template: its symbols are data, so only the
    /// unquoted holes lower. `depth` tracks quasiquote nesting so an inner
    /// `` ` `` consumes its own unquote before the outer template's holes are
    /// reached.
    fn lower_scene_references_inside_quasiquote(
        &self,
        expression: &Expression,
        bound: &[String],
        depth: usize,
    ) -> Expression {
        let descend = |expression: &Expression, depth: usize| {
            self.lower_scene_references_inside_quasiquote(expression, bound, depth)
        };
        let unquote_hole = |inner: &Expression| {
            if depth == 1 {
                self.lower_scene_references_for_shipping(inner, bound)
            } else {
                self.lower_scene_references_inside_quasiquote(inner, bound, depth - 1)
            }
        };
        match expression {
            Expression::Quasiquote(inner) => {
                Expression::Quasiquote(Box::new(descend(inner, depth + 1)))
            }
            Expression::Unquote(inner) => Expression::Unquote(Box::new(unquote_hole(inner))),
            Expression::UnquoteSplicing(inner) => {
                Expression::UnquoteSplicing(Box::new(unquote_hole(inner)))
            }
            // Macros can emit the list spellings of these forms rather than
            // the parser's dedicated variants; both reach the shipped tick.
            Expression::List(items) | Expression::QuoteList(items) => {
                let head = match items.first() {
                    Some(Expression::Symbol(name)) if items.len() == 2 => Some(name.as_str()),
                    _ => None,
                };
                let lowered = match head {
                    Some("quasiquote") => {
                        vec![items[0].clone(), descend(&items[1], depth + 1)]
                    }
                    Some("unquote") | Some("unquote-splicing") => {
                        vec![items[0].clone(), unquote_hole(&items[1])]
                    }
                    _ => items.iter().map(|item| descend(item, depth)).collect(),
                };
                match expression {
                    Expression::QuoteList(_) => Expression::QuoteList(lowered),
                    _ => Expression::List(lowered),
                }
            }
            _ => expression.clone(),
        }
    }

    /// Quote a form that ships as data without expanding it (`def-song` rows,
    /// `def-accumulator` bodies, `:shader`/`:doc`-style auto-quoted values). Expansion is
    /// deliberately not run here, but the authoring VM's source-origin wrappers must still be
    /// stripped: they embed authoring byte offsets and a per-revision hash, which would make
    /// the shipped text depend on where in the buffer the form happened to sit.
    fn compile_captured_quoted_expression(
        &mut self,
        expression: &Expression,
    ) -> Result<(), CompilerError> {
        if !contains_source_origin_wrapper(expression) {
            return self.compile_quoted_expression(expression);
        }
        let residue = strip_source_origin_wrappers(expression.clone());
        self.compile_quoted_expression(&residue)
    }

    fn compile_captured_quoted_expression_preserving_quotes(
        &mut self,
        expression: &Expression,
    ) -> Result<(), CompilerError> {
        if !contains_source_origin_wrapper(expression) {
            return self.compile_quoted_expression_preserving_quotes(expression);
        }
        let residue = strip_source_origin_wrappers(expression.clone());
        self.compile_quoted_expression_preserving_quotes(&residue)
    }

    fn compile_quoted_expression(&mut self, expression: &Expression) -> Result<(), CompilerError> {
        match expression {
            Expression::List(items) | Expression::QuoteList(items) => {
                for item in items {
                    self.compile_quoted_expression(item)?;
                }
                self.emit(OpCode::MakeList(items.len()));
            }
            Expression::Symbol(s) | Expression::QuoteSymbol(s) => {
                let idx = self.use_string_constant(s);
                self.emit(OpCode::PushSymbol(idx));
            }
            Expression::Keyword(s) => {
                let idx = self.use_string_constant(s);
                self.emit(OpCode::PushKeyword(idx));
            }
            Expression::Number(n) => {
                let constant_idx = self.use_constant(*n);
                self.emit(OpCode::PushConst(constant_idx));
            }
            Expression::String(s) => {
                let str_idx = self.use_string_constant(s);
                self.emit(OpCode::PushStr(str_idx));
            }
            Expression::Quasiquote(inner) => {
                self.compile_quoted_expression(inner)?;
            }
            Expression::Unquote(inner) | Expression::UnquoteSplicing(inner) => {
                self.compile_quoted_expression(inner)?;
            }
        }

        Ok(())
    }

    /// Like `compile_quoted_expression`, but an inner `'x` / `'(...)` is captured
    /// as `(quote x)` data instead of being flattened into plain data. Used only
    /// for `def-sequencer` `:tick`/`:init` bodies, whose captured data is
    /// re-serialized to source (`format_lisp_source` prints the wrapper back as
    /// `'x`) and re-evaluated in the scheduler VM — without the wrapper, quotes
    /// authored inside a tick body would silently become live call forms there.
    fn compile_quoted_expression_preserving_quotes(
        &mut self,
        expression: &Expression,
    ) -> Result<(), CompilerError> {
        match expression {
            Expression::QuoteList(items) => {
                let quote_idx = self.use_string_constant("quote");
                self.emit(OpCode::PushSymbol(quote_idx));
                for item in items {
                    self.compile_quoted_expression_preserving_quotes(item)?;
                }
                self.emit(OpCode::MakeList(items.len()));
                self.emit(OpCode::MakeList(2));
            }
            Expression::QuoteSymbol(s) => {
                let quote_idx = self.use_string_constant("quote");
                self.emit(OpCode::PushSymbol(quote_idx));
                let idx = self.use_string_constant(s);
                self.emit(OpCode::PushSymbol(idx));
                self.emit(OpCode::MakeList(2));
            }
            Expression::List(items) => {
                for item in items {
                    self.compile_quoted_expression_preserving_quotes(item)?;
                }
                self.emit(OpCode::MakeList(items.len()));
            }
            other => self.compile_quoted_expression(other)?,
        }

        Ok(())
    }

    /// Consume the compiler and return the final global symbol table,
    /// so the VM can sync its own name→index mapping.
    pub fn into_global_names(self) -> GlobalNames {
        self.global_symbols
    }

    pub fn global_names(&self) -> GlobalNames {
        self.global_symbols.clone()
    }

    /// Move the compiled program state out of the compiler. The REPL path
    /// (`Vm::eval_str`) runs per keystroke on shortcut dispatch, so it must
    /// not deep-clone thousands of chunks/names/macros in either direction.
    pub fn take_chunks(&mut self) -> Vec<Chunk> {
        std::mem::take(&mut self.chunks)
    }

    pub fn take_global_names(&mut self) -> GlobalNames {
        std::mem::take(&mut self.global_symbols)
    }

    pub fn take_derived_bindings(&mut self) -> HashMap<String, u32> {
        std::mem::take(&mut self.derived_bindings)
    }

    pub fn take_state_bindings(&mut self) -> HashMap<String, u32> {
        std::mem::take(&mut self.state_bindings)
    }

    pub fn take_scene_bindings(&mut self) -> HashSet<String> {
        std::mem::take(&mut self.scene_bindings)
    }

    pub fn take_macros(&mut self) -> std::rc::Rc<HashMap<String, MacroDef>> {
        std::mem::take(&mut self.macros)
    }

    pub fn into_derived_bindings(self) -> HashMap<String, u32> {
        self.derived_bindings
    }

    pub fn derived_bindings(&self) -> HashMap<String, u32> {
        self.derived_bindings.clone()
    }

    pub fn state_bindings(&self) -> HashMap<String, u32> {
        self.state_bindings.clone()
    }

    pub fn next_node_id(&self) -> u32 {
        self.next_node_id
    }

    pub fn add_reactive_namespace(&mut self, name: String) {
        self.reactive_namespaces.insert(name);
    }

    fn alloc_node_id(&mut self) -> u32 {
        let id = self.next_node_id;
        self.next_node_id = self.next_node_id.saturating_add(1);
        id
    }

    fn compile_reactive_chunk(
        &mut self,
        node_id: u32,
        body: &[Expression],
        kind: ReactiveChunkKind,
    ) -> Result<usize, CompilerError> {
        let (chunk_idx, previous_chunk_idx) = self.new_chunk(Chunk {
            ops: vec![],
            constants: vec![],
            strings: vec![],
            symbols: vec![],
            upvalues: vec![],
            source_symbol: None,
            owner_symbol: None,
            source_file: self.source_file.clone(),
            source_module: None,
            origins: Vec::new(),
            lambda_list: None,
        });

        if kind != ReactiveChunkKind::Derived {
            self.emit(OpCode::EffectBegin(node_id));
        } else {
            self.emit(OpCode::DerivedBegin(node_id));
        }
        self.compile_block(body)?;
        if kind != ReactiveChunkKind::Derived {
            self.emit(if kind == ReactiveChunkKind::View { OpCode::EmitTree } else { OpCode::Pop });
            self.emit(OpCode::EffectEnd(node_id));
            self.emit(OpCode::PushNil);
        } else {
            self.emit(OpCode::DerivedEnd(node_id));
        }
        self.emit(OpCode::Return);

        let _ = self.scopes.pop();
        self.current_chunk = previous_chunk_idx;
        Ok(chunk_idx)
    }

    fn compile_named_derived_definition(
        &mut self,
        name: &str,
        body: &[Expression],
    ) -> Result<(), CompilerError> {
        let node_id = self.alloc_node_id();
        let chunk_idx = self.compile_reactive_chunk(node_id, body, ReactiveChunkKind::Derived)?;
        self.derived_bindings.insert(name.to_string(), node_id);
        self.emit(OpCode::InitDerived(node_id, chunk_idx));
        self.emit_symbol_store_for_definition(name);
        self.emit(OpCode::PushNil);
        Ok(())
    }

    fn compile_named_state_definition(
        &mut self,
        name: &str,
        initial: &Expression,
    ) -> Result<(), CompilerError> {
        // Registry auto-qualification (spec §5): a defstate inside a
        // declared module keys `state_bindings` qualified
        // (`eseq.mixer/panel-visible`); vanilla files keep flat keys so
        // serialized identity does not shift.
        let key = self.qualify_registration_name(name);
        let node_id = self
            .state_bindings
            .get(&key)
            .copied()
            .unwrap_or_else(|| self.alloc_node_id());
        self.state_bindings.insert(key, node_id);
        self.compile_expression(initial)?;
        self.emit(OpCode::InitState(node_id));
        let global_idx = self.use_global_for_definition(name);
        self.emit(OpCode::StoreGlobal(global_idx));
        self.emit(OpCode::PushNil);
        Ok(())
    }

    fn compile_named_scene_definition(
        &mut self,
        name: &str,
        default: &Expression,
    ) -> Result<(), CompilerError> {
        let key = self.qualify_registration_name(name);
        self.scene_bindings.insert(key.clone());

        let name_idx = self.use_string_constant(&key);
        self.emit(OpCode::PushStr(name_idx));
        self.compile_expression(default)?;
        self.emit_symbol_load("__defscene-register");
        self.emit(OpCode::Call(2));

        // Intern a real global definition so module export/visibility and the
        // ordinary symbol-resolution ladder treat defscene exactly like
        // defstate. Reads never use this fallback cell while the declaration
        // remains registered; they lower through `__defscene-resolve` below.
        let global_idx = self.use_global_for_definition(name);
        self.emit(OpCode::StoreGlobal(global_idx));
        self.emit(OpCode::PushNil);
        Ok(())
    }

    fn compile_custom_definition(&mut self, list: &[Expression]) -> Result<(), CompilerError> {
        let Expression::Symbol(name) = list.get(1).ok_or(CompilerError::InvalidArg)? else {
            return Err(CompilerError::InvalidArg);
        };
        let initial = list.get(2).ok_or(CompilerError::InvalidArg)?;
        let mut type_name = None;
        let mut doc = None;
        let mut choices = None;
        let mut range = [None, None, None];
        let mut index = 3;
        while index < list.len() {
            match list.get(index) {
                Some(Expression::Keyword(key)) if key == "choices" => {
                    choices = Some(list.get(index + 1).ok_or(CompilerError::InvalidArg)?.clone());
                    index += 2;
                }
                Some(Expression::Keyword(key)) if matches!(key.as_str(), "min" | "max" | "step") => {
                    let slot = match key.as_str() { "min" => 0, "max" => 1, _ => 2 };
                    range[slot] = Some(list.get(index + 1).ok_or(CompilerError::InvalidArg)?.clone());
                    index += 2;
                }
                Some(Expression::Keyword(key)) if key == "type" => {
                    let value = list.get(index + 1).ok_or(CompilerError::InvalidArg)?;
                    type_name = match value {
                        Expression::Keyword(value) | Expression::Symbol(value) => Some(value.clone()),
                        _ => return Err(CompilerError::InvalidArg),
                    };
                    index += 2;
                }
                Some(Expression::Keyword(key)) if key == "doc" => {
                    let Expression::String(value) = list.get(index + 1).ok_or(CompilerError::InvalidArg)? else {
                        return Err(CompilerError::InvalidArg);
                    };
                    doc = Some(value.clone());
                    index += 2;
                }
                _ => return Err(CompilerError::Message(
                    "defcustom syntax is (defcustom name default :type TYPE :doc \"…\" [:choices LIST] [:min N :max N :step N])".into()
                )),
            }
        }
        let type_name = type_name.ok_or_else(|| CompilerError::Message("defcustom requires :type".into()))?;
        let doc = doc.ok_or_else(|| CompilerError::Message("defcustom requires :doc".into()))?;

        let key = self.qualify_registration_name(name);
        let node_id = self.state_bindings.get(&key).copied().unwrap_or_else(|| self.alloc_node_id());
        self.state_bindings.insert(key, node_id);
        self.compile_expression(initial)?;
        self.emit(OpCode::Dup);
        self.emit(OpCode::InitState(node_id));
        let global_idx = self.use_global_for_definition(name);
        self.emit(OpCode::StoreGlobal(global_idx));
        for value in [name, type_name.as_str(), doc.as_str()] {
            let index = self.use_string_constant(value);
            self.emit(OpCode::PushStr(index));
        }
        match choices {
            Some(choices) => self.compile_expression(&choices)?,
            None => self.emit(OpCode::PushNil),
        }
        for bound in range {
            match bound {
                Some(bound) => self.compile_expression(&bound)?,
                None => self.emit(OpCode::PushNil),
            }
        }
        self.emit_symbol_load("__register-defcustom");
        self.emit(OpCode::Call(8));
        Ok(())
    }

    /// `#'h.f1…fn`, read as `(function h.f1…fn)` (kind-bindings spec §7.1):
    /// evaluate `h.f1…f(n-1)` by value like any dotted path (each step
    /// records its dependency), then `(__field-ref instance "fn")` builds the
    /// binding. A live host namespace head (`#'THEME.accent`) compiles to
    /// `(__ns-ref "THEME" "accent")`, its float slot's ref; a removed one
    /// (`#'SEQ.playing`) is a compile error.
    fn compile_field_binding(&mut self, list: &[Expression]) -> Result<(), CompilerError> {
        const USAGE: &str = "#' takes a field path like t.volume";
        let path = match list {
            [_, Expression::Symbol(path)] if !super::modules::is_qualified(path) => path,
            _ => return Err(CompilerError::Message(USAGE.to_string())),
        };
        let Some((prefix, last)) = path.rsplit_once('.') else {
            return Err(CompilerError::Message(USAGE.to_string()));
        };
        if path.split('.').any(str::is_empty) {
            return Err(CompilerError::Message(USAGE.to_string()));
        }
        let native = if self.reactive_namespaces.contains(prefix) {
            let idx = self.use_string_constant(prefix);
            self.emit(OpCode::PushStr(idx));
            crate::vm::NAMESPACE_REF_NATIVE
        } else if let Some(head) = self.removed_namespace_head(prefix) {
            let field = path[head.len() + 1..].split('.').next().unwrap_or_default();
            return Err(CompilerError::Message(format!(
                "#'{head}.{field} was removed; bind an eseq.kinds instance field \
                 instead, e.g. #'transport.playing or #'t.volume"
            )));
        } else if let Some((head, _)) = prefix.split_once('.')
            && self.reactive_namespaces.contains(head)
        {
            let field = path[head.len() + 1..].split('.').next().unwrap_or_default();
            return Err(CompilerError::Message(format!(
                "#'{path}: a reactive namespace binding takes one field, like #'{head}.{field}"
            )));
        } else {
            self.compile_expression(&Expression::Symbol(prefix.to_string()))?;
            crate::vm::FIELD_REF_NATIVE
        };
        let idx = self.use_string_constant(last);
        self.emit(OpCode::PushStr(idx));
        self.emit_symbol_load(native);
        self.emit(OpCode::Call(2));
        Ok(())
    }

    fn compile_set_statement(
        &mut self,
        target: &Expression,
        value: &Expression,
    ) -> Result<(), CompilerError> {
        match target {
            Expression::Symbol(name) => {
                if let Some(key) = self.scene_binding_for(name)
                    && matches!(self.resolve_symbol(name), SymbolResolution::Global(_))
                {
                    let name_idx = self.use_string_constant(&key);
                    self.emit(OpCode::PushStr(name_idx));
                    self.compile_expression(value)?;
                    self.emit_symbol_load("__defscene-set");
                    self.emit(OpCode::Call(2));
                    return Ok(());
                }

                let parts = if super::modules::is_qualified(name) {
                    vec![name.as_str()]
                } else {
                    name.splitn(2, '.').collect::<Vec<_>>()
                };
                if parts.len() == 2 && self.reactive_namespaces.contains(parts[0]) {
                    self.compile_expression(value)?;
                    if parts[1].contains('.') {
                        return Err(CompilerError::InvalidArg);
                    }
                    let ns_idx = self.use_string_constant(parts[0]);
                    let field_idx = self.use_string_constant(parts[1]);
                    self.emit(OpCode::StoreReactive(ns_idx, field_idx));
                    self.emit(OpCode::LoadReactive(ns_idx, field_idx));
                    return Ok(());
                }
                if parts.len() == 2 {
                    if self.removed_namespace_head(parts[0]).is_some() {
                        self.errors.push(removed_namespace_message(name, true));
                    }
                    let fields = parts[1].split('.').collect::<Vec<_>>();
                    self.emit_symbol_load(parts[0]);
                    for field in fields.iter().take(fields.len().saturating_sub(1)) {
                        let idx = self.use_string_constant(field);
                        self.emit(OpCode::GetField(idx));
                    }
                    self.compile_expression(value)?;
                    let last_idx =
                        self.use_string_constant(fields.last().copied().unwrap_or_default());
                    self.emit(OpCode::StoreField(last_idx));
                    return Ok(());
                }
                self.compile_expression(value)?;
                self.emit_symbol_store(name);
                self.emit_symbol_load(name);
                Ok(())
            }
            Expression::List(_) => Err(CompilerError::InvalidArg),
            Expression::Keyword(_) | Expression::String(_) | Expression::Number(_) => {
                Err(CompilerError::InvalidArg)
            }
            Expression::QuoteSymbol(_) | Expression::QuoteList(_) => Err(CompilerError::InvalidArg),
            Expression::Quasiquote(_)
            | Expression::Unquote(_)
            | Expression::UnquoteSplicing(_) => Err(CompilerError::InvalidArg),
        }?;

        Ok(())
    }

    fn compile_each_form(
        &mut self,
        source: &Expression,
        lambda: &Expression,
    ) -> Result<(), CompilerError> {
        self.compile_expression(source)?;
        match source {
            Expression::Symbol(path) => {
                let idx = self.use_string_constant(path);
                self.emit(OpCode::PushStr(idx));
            }
            _ => self.emit(OpCode::PushNil),
        }
        let lambda = self.rewrite_each_lambda(source, lambda)?;
        self.compile_expression(&lambda)?;
        self.emit_symbol_load("each");
        self.emit(OpCode::Call(3));
        Ok(())
    }

    fn rewrite_each_lambda(
        &mut self,
        source: &Expression,
        lambda: &Expression,
    ) -> Result<Expression, CompilerError> {
        let Expression::List(items) = lambda else {
            return Err(CompilerError::InvalidArg);
        };
        let Some((None, args, body)) = extract_function_definition(items) else {
            return Err(CompilerError::InvalidArg);
        };
        if !(1..=2).contains(&args.len()) {
            return Err(CompilerError::InvalidArg);
        }

        let (item_name, item_pattern, needs_destructure) = match &args[0] {
            Expression::Symbol(name) => (name.clone(), Expression::Symbol(name.clone()), false),
            Expression::List(pattern) => {
                let temp = self.alloc_temp_symbol("each_item");
                (temp.clone(), Expression::List(pattern.clone()), true)
            }
            _ => return Err(CompilerError::InvalidArg),
        };
        let index_name = if args.len() == 2 {
            match &args[1] {
                Expression::Symbol(name) => name.clone(),
                _ => return Err(CompilerError::InvalidArg),
            }
        } else {
            "__each_index".to_string()
        };

        let mut zip_bind_sources = HashMap::new();
        let positional_zip_bindings = if let (Expression::List(pattern), Some(zip_sources)) =
            (&args[0], extract_zip_sources(source))
        {
            if pattern.len() > zip_sources.len()
                || !pattern
                    .iter()
                    .all(|field| matches!(field, Expression::Symbol(_)))
            {
                return Err(CompilerError::InvalidArg);
            }

            let mut bindings = Vec::with_capacity(pattern.len());
            for (field, zip_source) in pattern.iter().zip(zip_sources.iter()) {
                let Expression::Symbol(name) = field else {
                    return Err(CompilerError::InvalidArg);
                };
                zip_bind_sources.insert(name.clone(), zip_source.clone());
                bindings.push(Expression::List(vec![
                    Expression::Symbol(name.clone()),
                    Expression::List(vec![
                        Expression::Symbol("nth".to_string()),
                        zip_source.clone(),
                        Expression::Symbol(index_name.clone()),
                    ]),
                ]));
            }
            Some(bindings)
        } else {
            None
        };

        let rewritten_body = body
            .iter()
            .map(|expr| {
                self.rewrite_each_bind_expr(
                    expr,
                    source,
                    &item_name,
                    &index_name,
                    &zip_bind_sources,
                )
            })
            .collect::<Vec<_>>();

        let mut lambda_args = vec![Expression::Symbol(item_name.clone())];
        if args.len() == 2 {
            lambda_args.push(Expression::Symbol(index_name.clone()));
        } else {
            lambda_args.push(Expression::Symbol(index_name.clone()));
        }

        let rewritten_body = if let Some(bindings) = positional_zip_bindings {
            vec![Expression::List(vec![
                Expression::Symbol("let".to_string()),
                Expression::List(bindings),
                if rewritten_body.len() == 1 {
                    rewritten_body[0].clone()
                } else {
                    let mut exprs = vec![Expression::Symbol("do".to_string())];
                    exprs.extend(rewritten_body.iter().cloned());
                    Expression::List(exprs)
                },
            ])]
        } else if needs_destructure {
            vec![Expression::List(vec![
                Expression::Symbol("let".to_string()),
                Expression::List(vec![Expression::List(vec![
                    item_pattern,
                    Expression::Symbol(item_name),
                ])]),
                if rewritten_body.len() == 1 {
                    rewritten_body[0].clone()
                } else {
                    let mut exprs = vec![Expression::Symbol("do".to_string())];
                    exprs.extend(rewritten_body.iter().cloned());
                    Expression::List(exprs)
                },
            ])]
        } else {
            rewritten_body
        };

        Ok(Expression::List(
            std::iter::once(Expression::Symbol("lambda".to_string()))
                .chain(std::iter::once(Expression::List(lambda_args)))
                .chain(rewritten_body)
                .collect(),
        ))
    }

    fn rewrite_each_bind_expr(
        &self,
        expr: &Expression,
        source: &Expression,
        item_name: &str,
        index_name: &str,
        zip_bind_sources: &HashMap<String, Expression>,
    ) -> Expression {
        let Expression::List(items) = expr else {
            return expr.clone();
        };

        if let Some(Expression::Symbol(name)) = items.first()
            && is_widget_name(name)
        {
            return self.rewrite_each_widget_bind(
                items,
                source,
                item_name,
                index_name,
                zip_bind_sources,
            );
        }

        Expression::List(
            items
                .iter()
                .map(|item| {
                    self.rewrite_each_bind_expr(
                        item,
                        source,
                        item_name,
                        index_name,
                        zip_bind_sources,
                    )
                })
                .collect(),
        )
    }

    fn rewrite_each_widget_bind(
        &self,
        items: &[Expression],
        source: &Expression,
        item_name: &str,
        index_name: &str,
        zip_bind_sources: &HashMap<String, Expression>,
    ) -> Expression {
        let mut out = Vec::with_capacity(items.len() + 4);
        let mut idx = 0;
        while idx < items.len() {
            match (items.get(idx), items.get(idx + 1)) {
                (Some(Expression::Keyword(key)), Some(Expression::Symbol(target)))
                    if key == "bind" && target == item_name =>
                {
                    out.push(Expression::Keyword("value".to_string()));
                    out.push(Expression::Symbol(target.clone()));
                    out.push(Expression::Keyword("on-change".to_string()));
                    out.push(Expression::List(vec![
                        Expression::Symbol("lambda".to_string()),
                        Expression::List(vec![Expression::Symbol("v".to_string())]),
                        Expression::List(vec![
                            Expression::Symbol("set!".to_string()),
                            source.clone(),
                            Expression::List(vec![
                                Expression::Symbol("set-nth".to_string()),
                                source.clone(),
                                Expression::Symbol(index_name.to_string()),
                                Expression::Symbol("v".to_string()),
                            ]),
                        ]),
                    ]));
                    idx += 2;
                }
                (Some(Expression::Keyword(key)), Some(Expression::Symbol(target)))
                    if key == "bind" && zip_bind_sources.contains_key(target) =>
                {
                    let zip_source = zip_bind_sources.get(target).expect("checked above").clone();
                    out.push(Expression::Keyword("value".to_string()));
                    out.push(Expression::Symbol(target.clone()));
                    out.push(Expression::Keyword("on-change".to_string()));
                    out.push(Expression::List(vec![
                        Expression::Symbol("lambda".to_string()),
                        Expression::List(vec![Expression::Symbol("v".to_string())]),
                        Expression::List(vec![
                            Expression::Symbol("set!".to_string()),
                            zip_source.clone(),
                            Expression::List(vec![
                                Expression::Symbol("set-nth".to_string()),
                                zip_source,
                                Expression::Symbol(index_name.to_string()),
                                Expression::Symbol("v".to_string()),
                            ]),
                        ]),
                    ]));
                    idx += 2;
                }
                (Some(item), _) => {
                    out.push(self.rewrite_each_bind_expr(
                        item,
                        source,
                        item_name,
                        index_name,
                        zip_bind_sources,
                    ));
                    idx += 1;
                }
                _ => break,
            }
        }
        Expression::List(out)
    }

    fn compile_widget_call(
        &mut self,
        widget_name: &str,
        list: &[Expression],
    ) -> Result<(), CompilerError> {
        let mut idx = 1;
        let mut arity = 0;
        while idx < list.len() {
            match list.get(idx) {
                Some(Expression::Keyword(key)) if key == "bind" => {
                    let Some(Expression::Symbol(target)) = list.get(idx + 1) else {
                        return Err(CompilerError::InvalidArg);
                    };

                    let value_kw = self.use_string_constant("value");
                    self.emit(OpCode::PushKeyword(value_kw));
                    arity += 1;
                    self.compile_expression(&Expression::Symbol(target.clone()))?;
                    arity += 1;

                    let on_change_kw = self.use_string_constant("on-change");
                    self.emit(OpCode::PushKeyword(on_change_kw));
                    arity += 1;
                    let callback_arg = "__eseq_bound_value".to_string();
                    let setter = Expression::List(vec![
                        Expression::Symbol("lambda".to_string()),
                        Expression::List(vec![Expression::Symbol(callback_arg.clone())]),
                        Expression::List(vec![
                            Expression::Symbol("set!".to_string()),
                            Expression::Symbol(target.clone()),
                            Expression::Symbol(callback_arg),
                        ]),
                    ]);
                    self.compile_expression(&setter)?;
                    arity += 1;
                    idx += 2;
                }
                // Auto-quote :material and :shader values (SDF shader expressions)
                Some(Expression::Keyword(key)) if key == "material" || key == "shader" => {
                    let kw_idx = self.use_string_constant(key);
                    self.emit(OpCode::PushKeyword(kw_idx));
                    arity += 1;
                    if let Some(val) = list.get(idx + 1) {
                        self.compile_captured_quoted_expression(val)?;
                        arity += 1;
                    }
                    idx += 2;
                }
                Some(expr) => {
                    self.compile_expression(expr)?;
                    arity += 1;
                    idx += 1;
                }
                None => break,
            }
        }

        self.compile_expression(&Expression::Symbol(widget_name.to_string()))?;
        self.emit(OpCode::Call(arity));
        Ok(())
    }

    fn compile_inline_derived(&mut self, body: &[Expression]) -> Result<(), CompilerError> {
        let node_id = self.alloc_node_id();
        let chunk_idx = self.compile_reactive_chunk(node_id, body, ReactiveChunkKind::Derived)?;
        self.emit(OpCode::InitDerived(node_id, chunk_idx));
        self.emit(OpCode::LoadDerived(node_id));
        Ok(())
    }

    fn compile_effect_form(&mut self, body: &[Expression]) -> Result<(), CompilerError> {
        let node_id = self.alloc_node_id();
        let chunk_idx = self.compile_reactive_chunk(node_id, body, ReactiveChunkKind::View)?;
        self.emit(OpCode::InitEffect(node_id, chunk_idx));
        Ok(())
    }

    fn compile_observer_form(&mut self, body: &[Expression]) -> Result<(), CompilerError> {
        let node_id = self.alloc_node_id();
        let chunk_idx = self.compile_reactive_chunk(node_id, body, ReactiveChunkKind::Observer)?;
        self.emit(OpCode::InitObserver(node_id, chunk_idx));
        Ok(())
    }

    /// `(def-kind name :sequencer (...) :state ((field default) ...) :view f)`
    /// (instance-kinds spec §3). Compiles to a call of the `def-kind` native
    /// with the name as a symbol and keyword/value pairs:
    ///
    /// - `:sequencer` is a graph `def-sequencer` body without the name,
    ///   captured as data exactly like graph-mode `def-sequencer` (each
    ///   element macro-expanded and quoted; a top-level `,x` still evaluates).
    /// - `:state`/`:document` become a list of `(field value)` entries (or
    ///   `(field value type)` for a typed `(field type :default d)`): the
    ///   field name as a symbol, the default EVALUATED here and the type as
    ///   data. An untyped nil default (`field`, `(field)`, `(field nil)`) is
    ///   an error (kind-bindings spec §3.3).
    /// - every other slot (`:view`, ...) evaluates normally.
    ///
    /// A `:key` makes it a singleton or keyed kind
    /// ([`Self::compile_def_keyed_kind`]).
    fn compile_def_kind_form(&mut self, list: &[Expression]) -> Result<(), CompilerError> {
        let Some(name) = list.get(1).map(|name| strip_source_origin_wrappers(name.clone())) else {
            return Err(CompilerError::Message("def-kind expects a kind name".to_string()));
        };
        let Expression::Symbol(name) = name else {
            return Err(CompilerError::Message(
                "def-kind expects a kind name symbol".to_string(),
            ));
        };
        let (slots, key) = def_kind_slots(&name, list)?;
        if let Some(key) = &key {
            return self.compile_def_keyed_kind(&name, key, &slots);
        }
        if slots.iter().any(|(slot, _)| slot == "host") {
            // kind-bindings spec §12 D5.
            return Err(CompilerError::Message(format!(
                "def-kind {name}: :host fields need :key"
            )));
        }
        let name_idx = self.use_string_constant(&name);
        self.emit(OpCode::PushSymbol(name_idx));
        let mut arity = 1;
        for (key, value) in slots {
            let key_idx = self.use_string_constant(&key);
            self.emit(OpCode::PushKeyword(key_idx));
            match key.as_str() {
                // `:generator` is captured as data like `:sequencer`
                // (docs/jaki-kind-spec.md §4); `:document` defaults evaluate
                // like `:state` ones (§3).
                "sequencer" | "generator" => self.compile_def_kind_sequencer(&name, &key, value)?,
                "state" | "document" => {
                    self.compile_def_kind_state(&name, &key, &KindKey::Created, value)?
                }
                // `:keymap eseq.sequencer-keys/sequencer-keys` names a mode;
                // a bare symbol is its name, never a variable read.
                "keymap" => match strip_source_origin_wrappers(value.clone()) {
                    Expression::Symbol(mode) if mode != "nil" => {
                        let mode_idx = self.use_string_constant(&mode);
                        self.emit(OpCode::PushSymbol(mode_idx));
                    }
                    _ => self.compile_expression(value)?,
                },
                _ => self.compile_expression(value)?,
            }
            arity += 2;
        }
        self.emit_symbol_load("def-kind");
        self.emit(OpCode::Call(arity));
        Ok(())
    }

    /// `(def-kind name :key (...) :host (...) :state (...))` (kind-bindings
    /// spec §3.1) compiles to `(__def-keyed-kind 'name :key '(...) ...)`.
    /// A singleton (`:key ()`) and an index-keyed kind (`:key (index)`)
    /// wrap it in `(def name ...)`, so the kind's name is an ordinary
    /// definition of the defining module, bound to the one instance or to
    /// the constructor `(name i)`; the form's value is that binding. A
    /// parent-keyed kind (`:key (parent index)`) binds nothing: its
    /// instances are reached through the parent. These kinds opt out of
    /// everything only created kinds have, so `:host` and `:state` are the
    /// only other slots.
    fn compile_def_keyed_kind(
        &mut self,
        name: &str,
        key: &KindKey,
        slots: &[(String, &Expression)],
    ) -> Result<(), CompilerError> {
        if let Some(message) = kind_name_widget_collision(name, key) {
            return Err(CompilerError::Message(message));
        }
        let name_idx = self.use_string_constant(name);
        self.emit(OpCode::PushSymbol(name_idx));
        let key_idx = self.use_string_constant(match key {
            KindKey::Local { .. } => "local-key",
            _ => "key",
        });
        self.emit(OpCode::PushKeyword(key_idx));
        // The key names as data: `(index)`, `(parent index)`, or
        // `((p1 p2 …) index)` for several parent kinds.
        let (parents, index): (&[String], Option<&String>) = match key {
            KindKey::Created | KindKey::Singleton => (&[], None),
            KindKey::Indexed { index } => (&[], Some(index)),
            KindKey::Under { parents, index } => (parents, Some(index)),
            // `:local-key (name …)`, all names as data.
            KindKey::Local { names } => (names.as_slice(), None),
        };
        for parent in parents {
            let parent_idx = self.use_string_constant(parent);
            self.emit(OpCode::PushSymbol(parent_idx));
        }
        let local = matches!(key, KindKey::Local { .. });
        if parents.len() > 1 && !local {
            self.emit(OpCode::MakeList(parents.len()));
        }
        if let Some(index) = index {
            let index_idx = self.use_string_constant(index);
            self.emit(OpCode::PushSymbol(index_idx));
        }
        let parts = if local {
            parents.len()
        } else {
            usize::from(!parents.is_empty()) + usize::from(index.is_some())
        };
        if parts == 0 {
            self.emit(OpCode::PushNil);
        } else {
            self.emit(OpCode::MakeList(parts));
        }
        let mut arity = 3;
        let what = if parts == 0 {
            "a singleton (:key ())"
        } else {
            "a keyed kind"
        };
        for (slot, value) in slots {
            match slot.as_str() {
                "key" => continue,
                "state" | "host" => {
                    let slot_idx = self.use_string_constant(slot);
                    self.emit(OpCode::PushKeyword(slot_idx));
                    if slot == "state" {
                        self.compile_def_kind_state(name, slot, key, value)?;
                    } else {
                        self.compile_def_kind_host(name, key, value)?;
                    }
                    arity += 2;
                }
                other => {
                    return Err(CompilerError::Message(format!(
                        "def-kind {name}: {what} has no :{other}; it takes only :host and :state"
                    )));
                }
            }
        }
        self.emit_symbol_load(crate::vm::DEF_KEYED_KIND_NATIVE);
        self.emit(OpCode::Call(arity));
        if !matches!(key, KindKey::Under { .. }) {
            self.emit_symbol_store_for_definition(name);
            self.emit_symbol_load(name);
        }
        Ok(())
    }

    /// `:host ((field type option…) ...)` (kind-bindings spec §3.2): each
    /// entry becomes `(field type option…)` with the name and type as data,
    /// `:set` evaluated (a function), `:range` as data and `:doc` as is.
    fn compile_def_kind_host(
        &mut self,
        kind: &str,
        key: &KindKey,
        value: &Expression,
    ) -> Result<(), CompilerError> {
        let shape = || CompilerError::Message(crate::vm::host_entry_shape_message(kind));
        let items = def_kind_entries(value).ok_or_else(shape)?;
        for item in &items {
            let Expression::List(entry) = item else {
                return Err(shape());
            };
            let [Expression::Symbol(field), ty, options @ ..] = entry.as_slice() else {
                return Err(shape());
            };
            check_def_kind_field_name(kind, "host", field, key)?;
            check_def_kind_field_type(ty).map_err(|error| {
                CompilerError::Message(format!("def-kind {kind}: :host field '{field}': {error}"))
            })?;
            let field_idx = self.use_string_constant(field);
            self.emit(OpCode::PushSymbol(field_idx));
            self.compile_quoted_expression(ty)?;
            if options.len() % 2 != 0 {
                return Err(shape());
            }
            for pair in options.chunks(2) {
                let Expression::Keyword(option) = &pair[0] else {
                    return Err(shape());
                };
                let option_message =
                    || CompilerError::Message(crate::vm::host_option_message(kind, field, option));
                let option_idx = self.use_string_constant(option);
                self.emit(OpCode::PushKeyword(option_idx));
                match (option.as_str(), &pair[1]) {
                    ("set", setter) => self.compile_expression(setter)?,
                    ("range", Expression::List(bounds))
                        if bounds.len() == 2
                            && bounds
                                .iter()
                                .all(|bound| matches!(bound, Expression::Number(_))) =>
                    {
                        self.compile_quoted_expression(&pair[1])?
                    }
                    ("doc", Expression::String(_)) => self.compile_expression(&pair[1])?,
                    // Metadata for widgets that configure themselves from the
                    // field (field-info): evaluated once, when def-kind runs,
                    // so :options can name a global list (its value then).
                    ("default" | "options", expr) => self.compile_expression(expr)?,
                    _ => return Err(option_message()),
                }
            }
            self.emit(OpCode::MakeList(2 + options.len()));
        }
        self.emit(OpCode::MakeList(items.len()));
        Ok(())
    }

    fn compile_def_kind_sequencer(
        &mut self,
        kind: &str,
        slot: &str,
        value: &Expression,
    ) -> Result<(), CompilerError> {
        match strip_source_origin_wrappers(value.clone()) {
            Expression::List(items) | Expression::QuoteList(items) => {
                for item in &items {
                    match item {
                        Expression::Unquote(inner) => self.compile_expression(inner)?,
                        _ => self.compile_expanded_quoted_expression(item)?,
                    }
                }
                self.emit(OpCode::MakeList(items.len()));
                Ok(())
            }
            Expression::Symbol(symbol) if symbol == "nil" => {
                self.emit(OpCode::PushNil);
                Ok(())
            }
            Expression::Unquote(inner) => self.compile_expression(&inner),
            _ => Err(CompilerError::Message(format!(
                "def-kind {kind}: :{slot} expects a def-sequencer body list"
            ))),
        }
    }

    fn compile_def_kind_state(
        &mut self,
        kind: &str,
        slot: &str,
        key: &KindKey,
        value: &Expression,
    ) -> Result<(), CompilerError> {
        let items = def_kind_entries(value).ok_or_else(|| {
            CompilerError::Message(format!(
                "def-kind {kind}: :{slot} expects ((field default) ...)"
            ))
        })?;
        // `def_kind_entries` strips source-origin wrappers at every level,
        // so the entries below are already unwrapped.
        let nil_default =
            |field: &str| CompilerError::Message(crate::vm::nil_default_message(kind, slot, field));
        let entry_shape =
            || CompilerError::Message(crate::vm::state_entry_shape_message(kind, slot));
        for item in &items {
            // `(field default)`, or `(field type :default d)`, which becomes
            // `(field d type)` with the type as data (kind-bindings spec
            // §3.3). nil says nothing about a type, so a nil default needs
            // the typed form.
            let entry = match item {
                Expression::List(entry) => entry,
                Expression::Symbol(field) => return Err(nil_default(field)),
                _ => return Err(entry_shape()),
            };
            let Some(Expression::Symbol(field)) = entry.first() else {
                return Err(CompilerError::Message(format!(
                    "def-kind {kind}: :{slot} field names must be symbols"
                )));
            };
            check_def_kind_field_name(kind, slot, field, key)?;
            let field_idx = self.use_string_constant(field);
            match entry.as_slice() {
                [_] => return Err(nil_default(field)),
                [_, Expression::Symbol(nil)] if nil == "nil" => return Err(nil_default(field)),
                [_, default] => {
                    self.emit(OpCode::PushSymbol(field_idx));
                    self.compile_expression(default)?;
                    self.emit(OpCode::MakeList(2));
                }
                [_, ty, Expression::Keyword(default_key), default] if default_key == "default" => {
                    check_def_kind_field_type(ty).map_err(|error| {
                        CompilerError::Message(format!(
                            "def-kind {kind}: :{slot} field '{field}': {error}"
                        ))
                    })?;
                    self.emit(OpCode::PushSymbol(field_idx));
                    self.compile_expression(default)?;
                    self.compile_quoted_expression(ty)?;
                    self.emit(OpCode::MakeList(3));
                }
                _ => return Err(entry_shape()),
            }
        }
        self.emit(OpCode::MakeList(items.len()));
        Ok(())
    }

    fn compile_effect_buffer_form(&mut self, body: &[Expression]) -> Result<(), CompilerError> {
        if body.len() < 2 {
            return Err(CompilerError::InvalidArg);
        }
        let target = match &body[0] {
            Expression::String(name) | Expression::Symbol(name) => name,
            _ => return Err(CompilerError::InvalidArg),
        };
        let node_id = self.alloc_node_id();
        let chunk_idx = self.compile_reactive_chunk(node_id, &body[1..], ReactiveChunkKind::View)?;
        let target_idx = self.use_string_constant(target);
        self.emit(OpCode::InitNamedEffect(node_id, chunk_idx, target_idx));
        Ok(())
    }

    fn compile_subtree_form(&mut self, body: &[Expression]) -> Result<(), CompilerError> {
        if body.len() != 3 {
            return Err(CompilerError::InvalidArg);
        }
        let Expression::Keyword(key_kw) = &body[0] else {
            return Err(CompilerError::InvalidArg);
        };
        if key_kw != "key" {
            return Err(CompilerError::InvalidArg);
        }
        self.compile_expression(&body[1])?;
        let subtree_lambda = Expression::List(vec![
            Expression::Symbol("lambda".to_string()),
            Expression::List(vec![]),
            body[2].clone(),
        ]);
        self.compile_expression(&subtree_lambda)?;
        self.emit_symbol_load("subtree-owner");
        self.emit(OpCode::Call(2));
        Ok(())
    }

    fn chunk(&self) -> Option<&Chunk> {
        self.chunks.get(self.current_chunk)
    }

    fn chunk_mut(&mut self) -> Option<&mut Chunk> {
        self.chunks.get_mut(self.current_chunk)
    }

    fn use_constant(&mut self, num: f64) -> usize {
        let chunk = self.chunk_mut().unwrap();
        if let Some(index) = chunk.constants.iter().position(|r| *r == num) {
            return index;
        }
        let idx = chunk.constants.len();
        chunk.constants.push(num);
        idx
    }

    fn use_string_constant(&mut self, s: &str) -> usize {
        let chunk = self.chunk_mut().unwrap();
        if let Some(index) = chunk.strings.iter().position(|r| r == s) {
            return index;
        }
        let idx = chunk.strings.len();
        chunk.strings.push(s.to_string());
        idx
    }

    fn get_scope_mut(&mut self) -> &mut Scope {
        self.scopes.last_mut().unwrap()
    }

    /// True when `name` resolves to a local or upvalue somewhere in the scope
    /// chain (i.e. a builtin like `nth` has been shadowed). Read-only variant
    /// of resolve_symbol that never captures upvalues.
    fn symbol_is_locally_bound(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| {
            scope.symbols.iter().any(|s| s == name) || scope.upvalues.iter().any(|s| s == name)
        })
    }

    fn resolve_symbol(&mut self, name: &str) -> SymbolResolution {
        if let Some(idx) = self.get_scope_mut().symbols.iter().position(|s| *s == name) {
            return SymbolResolution::Local(idx);
        }

        // Walk the entire scope chain (from innermost parent outward) looking
        // for a local or upvalue that matches. This handles multi-level upvalue
        // capture needed by sequential let desugaring.
        let found_in_ancestor = self
            .scopes
            .iter()
            .rev()
            .skip(1) // skip current scope (already checked above)
            .any(|scope| {
                scope.symbols.iter().any(|s| *s == name)
                    || scope.upvalues.iter().any(|s| *s == name)
            });

        if found_in_ancestor {
            let current = self.get_scope_mut();
            let upvalues_idx = current.upvalues.len();
            current.upvalues.push(name.to_string());
            return SymbolResolution::Upvalue(upvalues_idx);
        }

        let idx = self.use_global(name);
        SymbolResolution::Global(idx)
    }

    fn use_global(&mut self, name: &str) -> usize {
        let resolved = self.resolve_global_name(name);
        self.global_symbols.intern(resolved)
    }

    /// Resolution ladder for global names (module-system spec §3).
    /// Qualified `X/name`: `X` resolves as an import alias first, then as a
    /// namespace (current module, blessed core, implicit, or one with
    /// existing definitions); unknown alias/namespace is a compile error.
    /// Bare names: current module → `:refer`red symbols → flat entry (Rust
    /// natives and host-registered globals stay unqualified) → intern new
    /// names under the current module. Mirrored at runtime by
    /// `VM::resolve_global_read_index` — keep the two in sync.
    fn resolve_global_name(&mut self, name: &str) -> String {
        if self.reactive_namespaces.contains(name) {
            return name.to_string();
        }
        if let Some((ns, base)) = super::modules::split_qualified(name) {
            let full_ns = self
                .import_aliases
                .get(ns)
                .cloned()
                .unwrap_or_else(|| ns.to_string());
            if full_ns != self.current_module && self.hidden_by(&full_ns, base) {
                self.warn_once(format!(
                    "warning: {full_ns}/{base} is not exported by {full_ns}; \
                     referencing it from {} may break on update",
                    self.current_module
                ));
            }
            if !self.namespace_is_known(&full_ns) {
                if full_ns.contains('.') {
                    // Dotted = full module name: the §3 escape hatch may
                    // define into or reference a module before it loads, so
                    // this warns instead of erroring and the namespace
                    // becomes known for the rest of the unit.
                    self.warn_once(format!(
                        "warning: namespace '{full_ns}' in '{name}' has no import and no \
                         definitions yet (cross-module escape hatch, or a load-order gap)"
                    ));
                    self.known_namespaces.insert(full_ns.clone());
                } else {
                    // Undotted = alias-shaped: a typo'd or missing import.
                    self.errors.push(format!(
                        "unknown alias or namespace '{ns}' in reference '{name}' \
                         (no import in scope and no module of that name)"
                    ));
                }
            }
            let resolved = super::modules::qualify(&full_ns, base);
            // Core namespaces resolve without import, and their natives
            // may still be registered flat: `eseq.core/label` (or an
            // explicit `eseq.vanilla/x`) falls back to the flat entry when
            // no qualified one exists (mirrors VM::resolve_global_read_index).
            if (super::modules::CORE_NAMESPACES.contains(&full_ns.as_str())
                || full_ns == super::modules::IMPLICIT_MODULE)
                && !self.global_symbols.contains(&resolved)
                && self.global_symbols.contains(base)
            {
                return base.to_string();
            }
            return resolved;
        }
        let qualified = super::modules::qualify(&self.current_module, name);
        // A declared module's own entry wins over everything but lexical
        // scope (spec §3); the implicit eseq.vanilla entry is checked
        // AFTER compat aliases below, because a converted symbol's stale
        // vanilla slot (left interned from before the conversion) is
        // exactly what an alias exists to supersede.
        if self.declared_module().is_some() && self.global_symbols.contains(&qualified)
        {
            return qualified;
        }
        if let Some(target) = self.refers.get(name) {
            return target.clone();
        }
        if self.global_symbols.contains(&qualified) {
            return qualified;
        }
        if self.global_symbols.contains(name) {
            return name.to_string();
        }
        qualified
    }

    /// A namespace is known if it is the current module, the implicit
    /// module, a blessed core namespace, an imported module, one a
    /// qualified `def` in this unit targets, or one with existing
    /// definitions in the global or macro tables (covers hand-rolled
    /// legacy names and modules loaded earlier).
    fn namespace_is_known(&self, ns: &str) -> bool {
        if ns == self.current_module
            || ns == super::modules::IMPLICIT_MODULE
            || super::modules::CORE_NAMESPACES.contains(&ns)
            || self.known_namespaces.contains(ns)
            || self.import_aliases.values().any(|full| full == ns)
        {
            return true;
        }
        let prefix_len = ns.len();
        let has_prefix = |key: &str| {
            key.len() > prefix_len + 1
                && key.as_bytes()[prefix_len] == b'/'
                && key.starts_with(ns)
        };
        self.global_symbols.iter().any(|s| has_prefix(s))
            || self.macros.keys().any(|k| has_prefix(k))
    }

    /// The declared (non-implicit) module of this compile unit, if any.
    fn declared_module(&self) -> Option<String> {
        (self.current_module != super::modules::IMPLICIT_MODULE)
            .then(|| self.current_module.clone())
    }

    /// Registry auto-qualification (spec §5): registration-form names
    /// (`defstate`, `def-process`, …) prefix the current module unless
    /// already qualified. Headerless (eseq.vanilla) files keep flat keys —
    /// that is what keeps serialized identity stable until a file converts.
    ///
    /// An explicit `eseq.vanilla/name` registration (the §3 cross-module def
    /// escape hatch, used by hazard (i) to pin a `defstate` that Rust writes
    /// by bare spelling) registers under the **flat** key: vanilla's registry
    /// keyspace *is* the flat keyspace under slice 0, and neither
    /// `Compiler::state_binding_for` nor `VM::state_binding_node` has an
    /// implicit-module rung. Without this strip a pinned `(defstate
    /// eseq.vanilla/sbrowser-tab …)` would key `state_bindings` as
    /// `eseq.vanilla/sbrowser-tab` while every flat reader and writer looks up
    /// `sbrowser-tab`, so the binding would be invisible and `(set! …)` would
    /// StoreGlobal over the slot holding the NodeRef.
    fn qualify_registration_name(&self, name: &str) -> String {
        if super::modules::is_qualified(name) {
            return super::modules::strip_implicit(name).to_string();
        }
        if self.declared_module().is_none() {
            return name.to_string();
        }
        super::modules::qualify(&self.current_module, name)
    }

    /// Scene-binding lookup mirroring the §3 resolution ladder over the
    /// qualified declaration keyspace. Returns the canonical registration
    /// name passed across the host boundary.
    fn scene_binding_for(&self, name: &str) -> Option<String> {
        if self.scene_bindings.contains(name) {
            return Some(name.to_string());
        }
        if let Some((ns, base)) = super::modules::split_qualified(name) {
            let full_ns = self
                .import_aliases
                .get(ns)
                .map(String::as_str)
                .unwrap_or(ns);
            let key = if full_ns == super::modules::IMPLICIT_MODULE {
                base.to_string()
            } else {
                super::modules::qualify(full_ns, base)
            };
            return self.scene_bindings.contains(&key).then_some(key);
        }
        if self.declared_module().is_some() {
            let key = super::modules::qualify(&self.current_module, name);
            if self.scene_bindings.contains(&key) {
                return Some(key);
            }
        }
        if let Some(key) = self.refers.get(name)
            && self.scene_bindings.contains(key)
        {
            return Some(key.clone());
        }
        None
    }

    /// State-binding lookup mirroring the §3 resolution ladder over the
    /// (possibly qualified) `state_bindings` keyspace: exact key →
    /// current-module key → `:refer` target.
    fn state_binding_for(&self, name: &str) -> Option<u32> {
        if let Some(id) = self.state_bindings.get(name) {
            return Some(*id);
        }
        if let Some((ns, base)) = super::modules::split_qualified(name) {
            let full_ns = self
                .import_aliases
                .get(ns)
                .map(String::as_str)
                .unwrap_or(ns);
            // `eseq.vanilla/x` registers flat (see `qualify_registration_name`),
            // so the explicit escape-hatch spelling has to reduce to the flat
            // key or a pinned `defstate` read qualified would compile to
            // LoadGlobal and hand back the raw NodeRef.
            if full_ns == super::modules::IMPLICIT_MODULE {
                return self.state_bindings.get(base).copied();
            }
            return self
                .state_bindings
                .get(&super::modules::qualify(full_ns, base))
                .copied();
        }
        if self.declared_module().is_some()
            && let Some(id) = self
                .state_bindings
                .get(&super::modules::qualify(&self.current_module, name))
        {
            return Some(*id);
        }
        if let Some(id) = self
            .refers
            .get(name)
            .and_then(|qualified| self.state_bindings.get(qualified))
        {
            return Some(*id);
        }
        None
    }

    fn warn_once(&mut self, message: String) {
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    pub fn new_chunk(&mut self, mut chunk: Chunk) -> (usize, usize) {
        // Generated function/effect chunks can execute long after the top-level expansion has
        // returned. Give each such chunk its own balanced provenance scope.
        if let Some(origin) = self.active_expansion_origin.clone() {
            chunk.origins.push(std::rc::Rc::new(origin));
            chunk.ops.push(OpCode::ExpansionOriginBegin(chunk.origins.len() - 1));
        }
        // Stamp every chunk with the module current at its creation
        // (None = implicit eseq.vanilla). The entry chunk of a unit whose
        // (module …) form appears mid-file is re-stamped by that form.
        chunk.source_module = self.declared_module();
        chunk.owner_symbol = match (&chunk.source_symbol, &chunk.source_module) {
            (Some(name), Some(module)) if !crate::modules::is_qualified(name) => {
                Some(crate::modules::qualify(module, name))
            }
            (Some(name), _) => Some(name.clone()),
            (None, _) => self
                .chunks
                .get(self.current_chunk)
                .and_then(|enclosing| enclosing.owner_symbol.clone()),
        };
        let symbols = chunk.symbols.clone();
        let prev_chunk_idx = self.current_chunk;
        let new_chunk_idx = self.chunks.len();
        self.chunks.push(chunk);
        self.current_chunk = new_chunk_idx;

        self.scopes.push(Scope {
            chunk_idx: new_chunk_idx,
            symbols,
            upvalues: vec![],
        });

        (new_chunk_idx, prev_chunk_idx)
    }

    fn emit(&mut self, op: OpCode) {
        if matches!(&op, OpCode::Return) && self.active_expansion_origin.is_some() {
            self.chunk_mut().unwrap().ops.push(OpCode::ExpansionOriginEnd);
        }
        self.chunk_mut().unwrap().ops.push(op);
    }

    fn emit_symbol_load(&mut self, name: &str) {
        match self.resolve_symbol(name) {
            SymbolResolution::Global(idx) => {
                self.note_removed_form(name, idx);
                if let Some(key) = self.scene_binding_for(name) {
                    let name_idx = self.use_string_constant(&key);
                    self.emit(OpCode::PushStr(name_idx));
                    self.emit_symbol_load("__defscene-resolve");
                    self.emit(OpCode::Call(1));
                } else {
                    match self.state_binding_for(name) {
                        Some(node_id) => self.emit(OpCode::LoadState(node_id)),
                        None => self.emit(OpCode::LoadGlobal(idx)),
                    }
                }
            }
            SymbolResolution::Local(idx) => self.emit(OpCode::LoadLocal(idx)),
            SymbolResolution::Upvalue(idx) => self.emit(OpCode::LoadUpvalue(idx)),
        }
    }

    /// Returns the global index when the store went to a global.
    fn emit_symbol_store(&mut self, name: &str) -> Option<usize> {
        match self.resolve_symbol(name) {
            SymbolResolution::Global(idx) => {
                self.defined_globals.insert(idx);
                match self.state_binding_for(name) {
                    Some(node_id) => self.emit(OpCode::StoreState(node_id)),
                    None => self.emit(OpCode::StoreGlobal(idx)),
                }
                Some(idx)
            }
            SymbolResolution::Local(idx) => {
                self.emit(OpCode::StoreLocal(idx));
                None
            }
            SymbolResolution::Upvalue(idx) => {
                self.emit(OpCode::StoreUpvalue(idx));
                None
            }
        }
    }

    /// Definition sites (`def`, defstate, derived defs) in a DECLARED
    /// module always intern under that module: the reference ladder's
    /// flat-entry fallback exists so vanilla defs keep today's
    /// shadow-natives-in-place semantics, but inside a module it would
    /// silently define into (and clobber) a same-named flat native — the
    /// `select` builtin-widget collision found in S3 batch 1. Shadowing a
    /// flat/core name from a module warns (spec §3) and creates the
    /// module's own entry instead.
    fn emit_symbol_store_for_definition(&mut self, name: &str) -> Option<usize> {
        if self.declared_module().is_some()
            && !super::modules::is_qualified(name)
            && !self.reactive_namespaces.contains(name)
        {
            let idx = self.use_global_for_definition(name);
            match self.state_binding_for(name) {
                Some(node_id) => self.emit(OpCode::StoreState(node_id)),
                None => self.emit(OpCode::StoreGlobal(idx)),
            }
            return Some(idx);
        }
        self.emit_symbol_store(name)
    }

    /// Index for a definition-site global: in a declared module, always the
    /// module-qualified entry (see `emit_symbol_store_for_definition`);
    /// otherwise the ordinary reference ladder.
    fn use_global_for_definition(&mut self, name: &str) -> usize {
        let idx = self.use_global_for_definition_slot(name);
        self.defined_globals.insert(idx);
        idx
    }

    /// A removed legacy binding name (see [`REMOVED_BINDING_FORMS`]) loaded
    /// as a global that no earlier unit defined: checked when the unit
    /// finishes, in case the unit defines it after this use.
    fn note_removed_form(&mut self, name: &str, idx: usize) {
        if idx < self.initial_global_count {
            return;
        }
        if let Some((form, _)) = REMOVED_BINDING_FORMS.iter().find(|(form, _)| *form == name) {
            self.removed_form_uses.push((form, idx));
        }
    }

    /// The removed host namespace (see [`REMOVED_HOST_NAMESPACES`]) a
    /// dotted path's head names, unless it is registered, a local, or a
    /// global the code defines (`(def AGENT …)`, here or in an earlier unit).
    fn removed_namespace_head<'p>(&self, head: &'p str) -> Option<&'p str> {
        let head = head.split('.').next().unwrap_or(head);
        (REMOVED_HOST_NAMESPACES.contains(&head)
            && !self.reactive_namespaces.contains(head)
            && !self.symbol_is_locally_bound(head)
            && !self.global_is_defined(head))
        .then_some(head)
    }

    /// Whether bare `name` resolves to a global that existed before this
    /// unit or that this unit stores into (no interning, unlike
    /// `resolve_global_name`).
    fn global_is_defined(&self, name: &str) -> bool {
        let qualified = super::modules::qualify(&self.current_module, name);
        let candidates = [Some(name), Some(qualified.as_str()), self.refers.get(name).map(String::as_str)];
        candidates.into_iter().flatten().any(|candidate| {
            self.global_symbols
                .position(candidate)
                .is_some_and(|idx| idx < self.initial_global_count || self.defined_globals.contains(&idx))
        })
    }

    fn use_global_for_definition_slot(&mut self, name: &str) -> usize {
        if self.declared_module().is_none()
            || super::modules::is_qualified(name)
            || self.reactive_namespaces.contains(name)
        {
            return self.use_global(name);
        }
        if self.global_symbols.contains(name) {
            let module = self.current_module.clone();
            self.warn_once(format!(
                "warning: (def {name} …) in {module} does not replace the \
                 existing flat/core `{name}`; it defines {module}/{name} \
                 (use an explicit qualified def to overwrite the flat entry)"
            ));
        }
        let qualified = super::modules::qualify(&self.current_module, name);
        self.global_symbols.intern(qualified)
    }

    fn compile_quasiquote(&mut self, expr: &Expression) -> Result<(), CompilerError> {
        match expr {
            Expression::Unquote(inner) => self.compile_expression(inner),
            Expression::UnquoteSplicing(_) => Err(CompilerError::InvalidArg),
            Expression::List(items) => {
                let has_splice = items
                    .iter()
                    .any(|item| matches!(item, Expression::UnquoteSplicing(_)));
                if !has_splice {
                    for item in items {
                        self.compile_quasiquote(item)?;
                    }
                    self.emit(OpCode::MakeList(items.len()));
                    return Ok(());
                }
                for item in items {
                    if let Expression::UnquoteSplicing(inner) = item {
                        self.compile_expression(inner)?;
                    } else {
                        self.compile_quasiquote(item)?;
                        self.emit(OpCode::MakeList(1));
                    }
                }
                self.emit(OpCode::ConcatLists(items.len()));
                Ok(())
            }
            Expression::QuoteList(items) => {
                let quote_idx = self.use_string_constant("quote");
                self.emit(OpCode::PushSymbol(quote_idx));
                self.compile_quasiquote(&Expression::List(items.clone()))?;
                self.emit(OpCode::MakeList(2));
                Ok(())
            }
            Expression::Symbol(symbol) => {
                let idx = self.use_string_constant(symbol);
                self.emit(OpCode::PushSymbol(idx));
                Ok(())
            }
            Expression::QuoteSymbol(symbol) => {
                let quote_idx = self.use_string_constant("quote");
                self.emit(OpCode::PushSymbol(quote_idx));
                let symbol_idx = self.use_string_constant(symbol);
                self.emit(OpCode::PushSymbol(symbol_idx));
                self.emit(OpCode::MakeList(2));
                Ok(())
            }
            Expression::Quasiquote(inner) => self.compile_quasiquote(inner),
            other => self.compile_expression(other),
        }
    }

    fn compile_macro_function(
        &mut self,
        name: &str,
        params: &[String],
        rest_param: Option<&str>,
        body: &Expression,
    ) -> Result<usize, CompilerError> {
        let mut symbols = params.to_vec();
        if let Some(rest) = rest_param {
            symbols.push(rest.to_string());
        }
        // A `&rest` macro binds through the lambda-list path, which packs
        // the trailing arguments into the rest list.
        let lambda_list = rest_param.map(|_| {
            std::rc::Rc::new(LambdaList {
                required: params.len(),
                optional: 0,
                rest: true,
                keys: Vec::new(),
                allow_other_keys: false,
            })
        });
        let (chunk_idx, previous_chunk_idx) = self.new_chunk(Chunk {
            ops: vec![],
            constants: vec![],
            strings: vec![],
            symbols,
            upvalues: vec![],
            source_symbol: Some(name.to_string()),
            owner_symbol: None,
            source_file: self.source_file.clone(),
            source_module: self.declared_module(),
            origins: Vec::new(),
            lambda_list,
        });
        self.compile_expression(body)?;
        let scope = self.scopes.pop().unwrap();
        self.emit(OpCode::Return);
        self.current_chunk = previous_chunk_idx;
        if !scope.upvalues.is_empty() {
            return Err(CompilerError::Message(format!(
                "macro `{name}` unexpectedly captured lexical bindings"
            )));
        }
        Ok(chunk_idx)
    }

    pub fn compile_function(
        &mut self,
        name: Option<String>,
        args: Vec<Expression>,
        body: Vec<Expression>,
    ) -> Result<Option<usize>, CompilerError> {
        let mut symbols = Vec::with_capacity(args.len());
        let mut wrapped_body = if body.len() == 1 {
            body[0].clone()
        } else {
            let mut exprs = vec![Expression::Symbol("do".to_string())];
            exprs.extend(body.iter().cloned());
            Expression::List(exprs)
        };
        let lambda_list = parse_lambda_list(name.as_deref(), &args)?;
        let args = match &lambda_list {
            Some(parsed) => parsed.required.clone(),
            None => args,
        };
        let mut arg_symbols = Vec::with_capacity(args.len());
        for arg in args.iter() {
            match arg {
                Expression::Symbol(s) => arg_symbols.push(s.to_string()),
                Expression::List(_) => {
                    let temp = self.alloc_temp_symbol("arg");
                    arg_symbols.push(temp);
                }
                _ => return Err(CompilerError::InvalidArg),
            }
        }
        // A fixed-arity function destructures a pattern parameter around its
        // body; a lambda-list function does it into locals ahead of its
        // defaults prologue (below), so defaults can read the fields.
        if lambda_list.is_none() {
            for (arg, symbol) in args.iter().zip(arg_symbols.iter()).rev() {
                if matches!(arg, Expression::List(_)) {
                    wrapped_body = self.desugar_pattern_binding(
                        arg,
                        Expression::Symbol(symbol.clone()),
                        wrapped_body,
                    )?;
                }
            }
        }
        symbols.extend(arg_symbols);
        let runtime_lambda_list = lambda_list.as_ref().map(|parsed| {
            symbols.extend(parsed.optional.iter().map(|(param, _)| param.clone()));
            symbols.extend(parsed.rest.iter().cloned());
            symbols.extend(parsed.keys.iter().map(|(param, _)| param.clone()));
            std::rc::Rc::new(LambdaList {
                required: parsed.required.len(),
                optional: parsed.optional.len(),
                rest: parsed.rest.is_some(),
                keys: parsed.keys.iter().map(|(param, _)| param.clone()).collect(),
                allow_other_keys: parsed.allow_other_keys,
            })
        });
        // (pattern temp local, field, field local) for a lambda-list
        // function's destructured required parameters.
        let mut destructured = Vec::new();
        if lambda_list.is_some() {
            for (idx, arg) in args.iter().enumerate() {
                let Expression::List(fields) = arg else {
                    continue;
                };
                for field in fields {
                    let Expression::Symbol(field) = field else {
                        return Err(CompilerError::InvalidArg);
                    };
                    destructured.push((symbols[idx].clone(), field.clone(), symbols.len()));
                    symbols.push(field.clone());
                }
            }
        }
        let (new_chunk_idx, previous_chunk_idx) = self.new_chunk(Chunk {
            ops: vec![],
            constants: vec![],
            strings: vec![],
            symbols,
            upvalues: vec![],
            source_symbol: name.clone(),
            owner_symbol: None,
            source_file: self.source_file.clone(),
            source_module: None,
            origins: Vec::new(),
            lambda_list: runtime_lambda_list.clone(),
        });
        if let (Some(parsed), Some(layout)) = (&lambda_list, &runtime_lambda_list) {
            for (temp, field, local) in &destructured {
                self.compile_expression(&Expression::List(vec![
                    Expression::Symbol("get".to_string()),
                    Expression::Symbol(temp.clone()),
                    Expression::Keyword(field.clone()),
                ]))?;
                self.emit(OpCode::StoreLocal(*local));
            }
            // Prologue: each unsupplied optional/key local gets its default,
            // evaluated here in the callee so it can read earlier params.
            // (local, name, default; None for the rest local)
            let mut later_params: Vec<(usize, &str, Option<&Option<Expression>>)> = Vec::new();
            for (idx, (param, default)) in parsed.optional.iter().enumerate() {
                later_params.push((layout.required + idx, param, Some(default)));
            }
            if let Some(rest) = &parsed.rest {
                later_params.push((layout.rest_slot(), rest, None));
            }
            for (idx, (param, default)) in parsed.keys.iter().enumerate() {
                later_params.push((layout.key_base() + idx, param, Some(default)));
            }
            for (position, &(local, param, default)) in later_params.iter().enumerate() {
                let Some(default) = default else {
                    continue;
                };
                if let Some(default) = default {
                    let later = later_params[position..].iter().map(|&(_, name, _)| name);
                    if let Some(read) = first_symbol_read(default, &later.collect::<Vec<_>>()) {
                        return Err(CompilerError::Message(format!(
                            "{}: the default for `{param}` reads `{read}`, which is not bound yet; defaults see earlier parameters only",
                            name.as_deref().unwrap_or("lambda")
                        )));
                    }
                }
                let jump_idx = self.op_idx();
                self.emit(OpCode::JumpIfLocalBound(local, 0));
                match default {
                    Some(default) => self.compile_expression(default)?,
                    None => self.emit(OpCode::PushNil),
                }
                self.emit(OpCode::StoreLocal(local));
                let offset = self.op_idx() - jump_idx;
                self.chunk_mut().unwrap().ops[jump_idx] = OpCode::JumpIfLocalBound(local, offset);
            }
        }
        self.compile_expression(&wrapped_body)?;

        let scope = self.scopes.pop().unwrap();
        if let Some(chunk) = self.chunks.get_mut(new_chunk_idx) {
            chunk.upvalues = scope.upvalues.clone();
        }
        self.emit(OpCode::Return);
        self.current_chunk = previous_chunk_idx;

        for upvalue_name in &scope.upvalues {
            let resolved = self.resolve_symbol(upvalue_name);
            match resolved {
                SymbolResolution::Local(idx) => self.emit(OpCode::LoadLocal(idx)),
                SymbolResolution::Upvalue(idx) => self.emit(OpCode::LoadUpvalue(idx)),
                _ => {}
            }
        }
        self.emit(OpCode::MakeClosure(new_chunk_idx, scope.upvalues.len()));
        let mut global = None;
        if let Some(name) = name {
            global = self.emit_symbol_store_for_definition(&name);
            self.emit(OpCode::PushNil);
        }

        Ok(global)
    }

    pub fn op_idx(&self) -> usize {
        self.chunk().unwrap().ops.len()
    }

    pub fn compile_if_statement(
        &mut self,
        condition: &Expression,
        then_body: &Expression,
        else_body: Option<&Expression>,
    ) -> Result<(), CompilerError> {
        self.compile_expression(condition)?;
        let jump_op_idx = self.op_idx();
        self.emit(OpCode::JumpIfFalse(0));
        self.compile_expression(then_body)?;
        let then_end_idx = self.op_idx();
        self.emit(OpCode::Jump(0));
        let else_begin_idx = self.op_idx();
        let jump_false_increment = else_begin_idx - jump_op_idx;
        self.chunk_mut().unwrap().ops[jump_op_idx] = OpCode::JumpIfFalse(jump_false_increment);
        match else_body {
            Some(else_body) => self.compile_expression(else_body)?,
            None => self.compile_expression(&Expression::Symbol("nil".to_string()))?,
        }
        let else_end_idx = self.op_idx();
        self.chunk_mut().unwrap().ops[then_end_idx] = OpCode::Jump(else_end_idx - then_end_idx);
        Ok(())
    }

    pub fn compile_match_statement(
        &mut self,
        value: Expression,
        branches: Vec<(Expression, Expression)>,
        default: Option<Expression>,
    ) -> Result<(), CompilerError> {
        let match_value_symbol = Expression::Symbol("__eseq_match_value".to_string());
        let default_expr = default.unwrap_or(Expression::Symbol("nil".to_string()));
        let nested_ifs =
            branches
                .into_iter()
                .rev()
                .fold(default_expr, |else_body, (pattern, body)| {
                    Expression::List(vec![
                        Expression::Symbol("if".to_string()),
                        Expression::List(vec![
                            Expression::Symbol("=".to_string()),
                            match_value_symbol.clone(),
                            pattern,
                        ]),
                        body,
                        else_body,
                    ])
                });
        let desugared = Expression::List(vec![
            Expression::Symbol("let".to_string()),
            Expression::List(vec![Expression::List(vec![match_value_symbol, value])]),
            nested_ifs,
        ]);
        self.compile_expression(&desugared)
    }

    fn compile_block(&mut self, expressions: &[Expression]) -> Result<(), CompilerError> {
        if expressions.is_empty() {
            self.emit(OpCode::PushNil);
            return Ok(());
        }

        for (idx, expression) in expressions.iter().enumerate() {
            self.compile_expression(expression)?;
            if idx + 1 < expressions.len() {
                self.emit(OpCode::Pop);
            }
        }
        Ok(())
    }

    fn compile_let_statement(
        &mut self,
        bindings_expr: &Expression,
        body: &[Expression],
    ) -> Result<(), CompilerError> {
        let Expression::List(bindings) = bindings_expr else {
            return Err(CompilerError::InvalidArg);
        };

        // Sequential binding (let*): each binding can reference previous ones.
        // Desugared into nested single-binding lets:
        //   (let ((a 1) (b a)) body)
        //   → ((fn (a) ((fn (b) body) a)) 1)
        let desugared = self.desugar_let_sequential(bindings, body)?;
        self.compile_expression(&desugared)
    }

    fn desugar_let_sequential(
        &mut self,
        bindings: &[Expression],
        body: &[Expression],
    ) -> Result<Expression, CompilerError> {
        if bindings.is_empty() {
            if body.len() == 1 {
                return Ok(body[0].clone());
            }
            let mut exprs = vec![Expression::Symbol("do".to_string())];
            exprs.extend_from_slice(body);
            return Ok(Expression::List(exprs));
        }

        let Expression::List(pair) = &bindings[0] else {
            return Err(CompilerError::InvalidArg);
        };
        if pair.len() != 2 {
            return Err(CompilerError::InvalidArg);
        }

        let inner = self.desugar_let_sequential(&bindings[1..], body)?;
        self.desugar_pattern_binding(&pair[0], pair[1].clone(), inner)
    }

    pub fn compile_list(&mut self, list: &[Expression]) -> Result<(), CompilerError> {
        // Cleared on entry so it only suppresses re-interception of the single form the
        // branch below re-wraps; nested macro calls inside it are still intercepted.
        let reentered_source_origin = std::mem::take(&mut self.compiling_source_origin_payload);
        // Calls parsed from authored source are wrapped with their byte range and revision.
        // Keep the wrapper around the expansion while compiling so both compile-time failures
        // and later execution of generated closures retain the macro call site's provenance.
        if !reentered_source_origin
            && let [
                Expression::Symbol(origin_native),
                Expression::Number(start),
                Expression::Number(end),
                Expression::String(revision),
                payload @ Expression::List(payload_items),
            ] = list
            && origin_native == SOURCE_ORIGIN_NATIVE
            && let Some(Expression::Symbol(macro_name)) = payload_items.first()
            && self.lookup_macro(macro_name).is_some()
        {
            let source = self
                .source_file
                .as_ref()
                .map(|path| path.display().to_string())
                .or_else(|| self.source_label.clone())
                .unwrap_or_else(|| "scratch".to_string());
            let origin = ExpansionOrigin {
                macro_name: macro_name.clone(),
                source,
                start_byte: *start as usize,
                end_byte: *end as usize,
                revision: revision.clone(),
            };
            let expanded = self.expand_macros(payload, 0).map_err(|error| {
                CompilerError::Message(format!(
                    "{}; {}",
                    compiler_error_description(&error),
                    origin.diagnostic()
                ))
            })?;
            // Re-wrap the expansion in the runtime `__source-origin` call: it is what stamps
            // widget maps produced by the residue with the macro call site's span/revision.
            let rewrapped = Expression::List(vec![
                Expression::Symbol(SOURCE_ORIGIN_NATIVE.to_string()),
                Expression::Number(*start),
                Expression::Number(*end),
                Expression::String(revision.clone()),
                expanded,
            ]);
            let previous_origin = self.active_expansion_origin.replace(origin.clone());
            let origins = &mut self.chunk_mut().unwrap().origins;
            origins.push(std::rc::Rc::new(origin.clone()));
            let origin_idx = origins.len() - 1;
            self.emit(OpCode::ExpansionOriginBegin(origin_idx));
            self.compiling_source_origin_payload = true;
            let result = self.compile_expression(&rewrapped);
            self.compiling_source_origin_payload = false;
            if result.is_ok() {
                self.emit(OpCode::ExpansionOriginEnd);
            }
            self.active_expansion_origin = previous_origin;
            return result.map_err(|error| {
                CompilerError::Message(format!(
                    "{}; {}",
                    compiler_error_description(&error),
                    origin.diagnostic()
                ))
            });
        }

        // Macro expansion: if the head is a macro name, expand and compile the result
        if let Some(Expression::Symbol(name)) = list.first() {
            if let Some(mac) = self.lookup_macro(name) {
                let arg_count = list.len() - 1;
                let arity_matches = match &mac.rest_param {
                    Some(_) => arg_count >= mac.params.len(),
                    None => arg_count == mac.params.len(),
                };
                if !arity_matches {
                    return Err(CompilerError::InvalidArg);
                }
                let call_expr = Expression::List(list.to_vec());
                let expanded = self.expand_macros(&call_expr, 0)?;
                if expanded == call_expr {
                    return Err(CompilerError::InvalidArg);
                }
                return self.compile_expression(&expanded);
            }
        }

        // Indexed reactive reads — (nth SEQ.field idx) and (len SEQ.field) —
        // compile to dedicated opcodes so the reactive DAG can record
        // per-index dependencies and skip subtree reruns when untouched
        // elements of a list change.
        if let Some(Expression::Symbol(head)) = list.first()
            && ((head == "nth" && list.len() == 3) || (head == "len" && list.len() == 2))
            && let Some(Expression::Symbol(target)) = list.get(1)
            && !self.symbol_is_locally_bound(head)
            && !self.derived_bindings.contains_key(target)
        {
            let parts: Vec<&str> = target.splitn(2, '.').collect();
            let well_formed = parts.len() == 2
                && !parts[0].is_empty()
                && !parts[1].is_empty()
                && !parts[1].contains('.');
            if well_formed && self.reactive_namespaces.contains(parts[0]) {
                let ns_idx = self.use_string_constant(parts[0]);
                let field_idx = self.use_string_constant(parts[1]);
                if head == "nth" {
                    self.compile_expression(&list[2])?;
                    self.emit(OpCode::LoadReactiveNth(ns_idx, field_idx));
                } else {
                    self.emit(OpCode::LoadReactiveLen(ns_idx, field_idx));
                }
                return Ok(());
            }
            // (nth x.field idx) on an instance records a dependency on that
            // element alone, so a list field edit reruns only the readers of
            // the elements it changed.
            if head == "nth"
                && well_formed
                && !super::modules::is_qualified(target)
                && self.removed_namespace_head(parts[0]).is_none()
            {
                self.emit_symbol_load(parts[0]);
                self.compile_expression(&list[2])?;
                let field_idx = self.use_string_constant(parts[1]);
                self.emit(OpCode::GetFieldNth(field_idx));
                return Ok(());
            }
        }

        if let Some(Expression::Symbol(widget_name)) = list.first()
            && is_widget_name(widget_name)
            && list
                .iter()
                .any(|expr| matches!(expr, Expression::Keyword(key) if key == "bind"))
        {
            return self.compile_widget_call(widget_name, list);
        }

        if let [Expression::Symbol(each), source, lambda] = list
            && each == "each"
        {
            return self.compile_each_form(source, lambda);
        }

        if let [
            Expression::Symbol(def),
            Expression::Symbol(name),
            Expression::List(state),
        ] = list
            && def == "def"
            && let Some(Expression::Symbol(form)) = state.first()
            && form == "state"
            && state.len() == 2
        {
            return self.compile_named_state_definition(name, &state[1]);
        }

        if let [
            Expression::Symbol(def),
            Expression::Symbol(name),
            Expression::List(derived),
        ] = list
            && def == "def"
            && let Some(Expression::Symbol(form)) = derived.first()
            && form == "derived"
        {
            return self.compile_named_derived_definition(name, &derived[1..]);
        }

        if let Some((name, args, body)) = extract_function_definition(list) {
            let Some(name) = name else {
                return self.compile_function(None, args, body).map(|_| ());
            };
            let mut body = body;
            let header = super::def_header::split_header(&name, &args, &body)
                .map_err(CompilerError::Message)?
                .map(|(header, body_start)| {
                    body.drain(..body_start);
                    header
                });
            if let Some(problem) = header.as_ref().and_then(|header| header.command_problem(&name)) {
                self.warn_once(problem);
            }
            if let Some(global) = self.compile_function(Some(name), args, body)? {
                self.definition_headers.push((global, header));
            }
            return Ok(());
        }

        if let Some((cond, then_body, else_body)) = extract_if_statement(list) {
            return self.compile_if_statement(cond, then_body, else_body);
        }

        if let Some((value, branches, default)) = extract_match_statement(list) {
            return self.compile_match_statement(value, branches, default);
        }

        if let Some(exprs) = extract_boolean_chain(list, "and") {
            let desugared = self.desugar_and(exprs)?;
            return self.compile_expression(&desugared);
        }

        if let Some(exprs) = extract_boolean_chain(list, "or") {
            let desugared = self.desugar_or(exprs)?;
            return self.compile_expression(&desugared);
        }

        if let [Expression::Symbol(thread), initial, stages @ ..] = list
            && (thread == "->" || thread == "->>")
        {
            let desugared = self.desugar_threading(initial, stages, thread == "->>")?;
            return self.compile_expression(&desugared);
        }

        // (eval expr) — compile expr to produce a string, then evaluate it at runtime
        if let (Some(Expression::Symbol(s)), Some(expr), 2) =
            (list.first(), list.get(1), list.len())
            && s == "eval"
        {
            self.compile_expression(expr)?;
            self.emit(OpCode::Eval);
            return Ok(());
        }

        if let Some(Expression::Symbol(s)) = list.first() {
            // (module NAME) — top-level declaration (spec §2 decision 1):
            // everything after it in this compile unit belongs to NAME.
            if s == "module" {
                if self.scopes.len() > 1 {
                    self.errors
                        .push("(module …) must appear at top level".to_string());
                } else if let (Some(Expression::Symbol(name)), 2) = (list.get(1), list.len()) {
                    if !super::modules::is_valid_module_name(name) {
                        self.errors.push(format!(
                            "invalid module name '{name}' (dotted segments, no '/')"
                        ));
                    } else if self.module_declared {
                        self.errors.push(format!(
                            "duplicate (module {name}) — one module form per file"
                        ));
                    } else {
                        self.module_declared = true;
                        self.current_module = name.clone();
                        // The unit's entry chunk was created before this
                        // form was seen; everything after it in the file
                        // belongs to the module, so re-stamp it (top-level
                        // registration calls run in the entry chunk).
                        let entry_idx = self.current_chunk;
                        if let Some(chunk) = self.chunks.get_mut(entry_idx) {
                            chunk.source_module = Some(name.clone());
                        }
                        // Register the declaration at runtime so `import`
                        // can treat the module as loaded (load-once).
                        let declare = Expression::List(vec![
                            Expression::Symbol("__module-declare".to_string()),
                            Expression::String(name.clone()),
                        ]);
                        return self.compile_expression(&declare);
                    }
                } else {
                    self.errors
                        .push("(module …) expects exactly one symbol name".to_string());
                }
                self.emit(OpCode::PushNil);
                return Ok(());
            }
            // (export sym …) — top-level, named-module-only declaration.
            // Runtime registration makes the same form append at the REPL;
            // file loads replace their set up front in eval_module_source.
            if s == "export" {
                if self.scopes.len() > 1 {
                    self.errors.push(
                        "(export …) must appear at top level, not inside a function".to_string(),
                    );
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                if !self.module_declared {
                    self.errors.push(
                        "(export …) requires a named module; declare a module first".to_string(),
                    );
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                let mut register = vec![
                    Expression::Symbol("__module-export".to_string()),
                    Expression::String(self.current_module.clone()),
                ];
                for entry in &list[1..] {
                    let Expression::Symbol(name) = entry else {
                        let message = if matches!(entry, Expression::List(_)) {
                            "(export …) list-shaped entries are reserved for re-export"
                        } else {
                            "(export …) expects bare symbol names"
                        };
                        self.errors.push(message.to_string());
                        continue;
                    };
                    if name.contains('/') {
                        self.errors.push(format!(
                            "export name '{name}' must be a bare, unqualified symbol"
                        ));
                        continue;
                    }
                    register.push(Expression::String(name.clone()));
                }
                return self.compile_expression(&Expression::List(register));
            }
            // (import NAME :as ALIAS) / (import NAME :refer (sym …)) —
            // load-once + alias/refer registration (spec §2 decision 2, §4).
            if s == "import" {
                if self.scopes.len() > 1 {
                    self.errors
                        .push("(import …) must appear at top level, not inside a function".to_string());
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                let Some(Expression::Symbol(module_name)) = list.get(1) else {
                    self.errors
                        .push("(import …) expects a module name symbol".to_string());
                    self.emit(OpCode::PushNil);
                    return Ok(());
                };
                if !super::modules::is_valid_module_name(module_name) {
                    self.errors
                        .push(format!("invalid module name '{module_name}' in import"));
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                let mut i = 2;
                while i < list.len() {
                    match (&list[i], list.get(i + 1)) {
                        (Expression::Keyword(k), Some(Expression::Symbol(alias)))
                            if k == "as" =>
                        {
                            self.import_aliases
                                .insert(alias.clone(), module_name.clone());
                            i += 2;
                        }
                        (Expression::Keyword(k), Some(Expression::List(syms)))
                            if k == "refer" =>
                        {
                            for sym in syms {
                                let Expression::Symbol(sym) = sym else {
                                    self.errors.push(format!(
                                        "import {module_name}: :refer expects symbols"
                                    ));
                                    continue;
                                };
                                self.refers.insert(
                                    sym.clone(),
                                    super::modules::qualify(module_name, sym),
                                );
                            }
                            i += 2;
                        }
                        _ => {
                            self.errors.push(format!(
                                "import {module_name}: expected :as ALIAS or :refer (sym …)"
                            ));
                            break;
                        }
                    }
                }
                self.known_namespaces.insert(module_name.clone());
                // Runtime half: resolve the name to a file and evaluate it
                // if and only if it has not been evaluated (spec §4).
                let load = Expression::List(vec![
                    Expression::Symbol("__import-module".to_string()),
                    Expression::String(module_name.clone()),
                ]);
                return self.compile_expression(&load);
            }
            // Advice-style user overrides (spec §6.1). The target is syntax,
            // not a value lookup: compile it to a canonical qualified string
            // plus a callback. Supported spellings are:
            //   (override module/name (lambda (args...) ...))
            //   (override module/name (args...) body...)
            //   (override module/name :around (original args...) body...)
            if s == "override" {
                let Some(Expression::Symbol(target)) = list.get(1) else {
                    self.errors.push(
                        "(override …) expects a qualified symbol target".to_string(),
                    );
                    self.emit(OpCode::PushNil);
                    return Ok(());
                };
                let Some((namespace, base)) = super::modules::split_qualified(target) else {
                    self.errors.push(format!(
                        "override target '{target}' must be module-qualified"
                    ));
                    self.emit(OpCode::PushNil);
                    return Ok(());
                };
                let namespace = self
                    .import_aliases
                    .get(namespace)
                    .cloned()
                    .unwrap_or_else(|| namespace.to_string());
                let target = super::modules::qualify(&namespace, base);
                if self.hidden_by(&namespace, base) {
                    self.warn_once(format!(
                        "warning: overriding {target}, which is not exported by {namespace}; \
                         this override may break on update"
                    ));
                }

                let (kind, callback) = match list.get(2) {
                    Some(Expression::Keyword(kind)) if kind == "around" => {
                        let Some(Expression::List(args)) = list.get(3) else {
                            self.errors.push(
                                "(override … :around …) expects (original args...) and a body"
                                    .to_string(),
                            );
                            self.emit(OpCode::PushNil);
                            return Ok(());
                        };
                        if args.is_empty() || list.len() < 5 {
                            self.errors.push(
                                "(override … :around …) requires original and a body".to_string(),
                            );
                            self.emit(OpCode::PushNil);
                            return Ok(());
                        }
                        let mut lambda = vec![
                            Expression::Symbol("lambda".to_string()),
                            Expression::List(args.clone()),
                        ];
                        lambda.extend_from_slice(&list[4..]);
                        ("around", Expression::List(lambda))
                    }
                    Some(Expression::List(items))
                        if matches!(items.first(), Some(Expression::Symbol(head)) if head == "lambda")
                            && list.len() == 3 =>
                    {
                        ("replace", list[2].clone())
                    }
                    Some(Expression::List(args)) if list.len() >= 4 => {
                        let mut lambda = vec![
                            Expression::Symbol("lambda".to_string()),
                            Expression::List(args.clone()),
                        ];
                        lambda.extend_from_slice(&list[3..]);
                        ("replace", Expression::List(lambda))
                    }
                    Some(callback) if list.len() == 3 => ("replace", callback.clone()),
                    _ => {
                        self.errors.push(
                            "(override …) expects a callback or argument list and body".to_string(),
                        );
                        self.emit(OpCode::PushNil);
                        return Ok(());
                    }
                };
                let register = Expression::List(vec![
                    Expression::Symbol("__register-override".to_string()),
                    Expression::String(target),
                    Expression::String(kind.to_string()),
                    callback,
                ]);
                return self.compile_expression(&register);
            }
            if s == "remove-override" || s == "disable-override" || s == "enable-override" {
                let Some(Expression::Symbol(target)) = list.get(1) else {
                    self.errors.push(format!(
                        "({s} …) expects a qualified symbol target"
                    ));
                    self.emit(OpCode::PushNil);
                    return Ok(());
                };
                if list.len() != 2 {
                    self.errors.push(format!("({s} …) expects exactly one target"));
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                let Some((namespace, base)) = super::modules::split_qualified(target) else {
                    self.errors.push(format!(
                        "{s} target '{target}' must be module-qualified"
                    ));
                    self.emit(OpCode::PushNil);
                    return Ok(());
                };
                let namespace = self
                    .import_aliases
                    .get(namespace)
                    .map(String::as_str)
                    .unwrap_or(namespace);
                let qualified = Expression::String(super::modules::qualify(namespace, base));
                let call = if s == "remove-override" {
                    vec![Expression::Symbol("__remove-override".to_string()), qualified]
                } else {
                    vec![
                        Expression::Symbol("__set-override-enabled".to_string()),
                        qualified,
                        Expression::Symbol(if s == "enable-override" { "true" } else { "false" }.to_string()),
                    ]
                };
                return self.compile_expression(&Expression::List(call));
            }
            if s == "disable-module-overrides" || s == "enable-module-overrides" {
                // The target is a module name, which is not a global, so it
                // is spelled as a bare symbol (or a string) and passed as text.
                let module = match list.get(1) {
                    Some(Expression::Symbol(module)) | Some(Expression::String(module))
                        if list.len() == 2 =>
                    {
                        module.clone()
                    }
                    _ => {
                        self.errors.push(format!("({s} …) expects exactly one module name"));
                        self.emit(OpCode::PushNil);
                        return Ok(());
                    }
                };
                let call = Expression::List(vec![
                    Expression::Symbol("__set-module-overrides-enabled".to_string()),
                    Expression::String(module),
                    Expression::Symbol(if s == "enable-module-overrides" { "true" } else { "false" }.to_string()),
                ]);
                return self.compile_expression(&call);
            }
            if s == "defmacro" && list.len() == 4 {
                let Expression::Symbol(name) = &list[1] else {
                    return Err(CompilerError::InvalidArg);
                };
                let Expression::List(params_expr) = &list[2] else {
                    return Err(CompilerError::InvalidArg);
                };
                let (params, rest_param) = parse_macro_params(name, params_expr)?;
                // Inside a declared module, bare macro names intern
                // qualified (`sdf/circle`); headerless (eseq.vanilla)
                // files keep flat keys until slice 3 so the patcher's
                // textual defmacro machinery is untouched.
                let key = if !super::modules::is_qualified(name)
                    && self.current_module != super::modules::IMPLICIT_MODULE
                {
                    super::modules::qualify(&self.current_module, name)
                } else {
                    name.clone()
                };
                let function_chunk = self.compile_macro_function(
                    &key,
                    &params,
                    rest_param.as_deref(),
                    &list[3],
                )?;
                std::rc::Rc::make_mut(&mut self.macros).insert(
                    key,
                    MacroDef {
                        params,
                        rest_param,
                        function_chunk,
                    },
                );
                self.emit(OpCode::PushNil);
                return Ok(());
            }
            if s == "defwidget" && list.len() >= 4 {
                // (defwidget name :key val ... :shader (sdf/layer ...))
                // Compile as a call to the "defwidget" native, but:
                // 1. Convert the name symbol to a string
                // 2. Auto-quote the :shader value so it's not evaluated
                let Expression::Symbol(widget_name) = &list[1] else {
                    return Err(CompilerError::InvalidArg);
                };
                let name_str = self.use_string_constant(widget_name);
                self.emit(OpCode::PushStr(name_str));
                let mut i = 2;
                let mut arity = 1; // name is first arg
                while i < list.len() {
                    if let Expression::Keyword(key) = &list[i] {
                        let idx = self.use_string_constant(key);
                        self.emit(OpCode::PushKeyword(idx));
                        arity += 1;
                        if (key == "shader" || key == "vertex" || key == "state" || key == "bindable")
                            && i + 1 < list.len()
                        {
                            // Auto-quote shader, vertex, state, and bindable expressions.
                            self.compile_captured_quoted_expression(&list[i + 1])?;
                        } else if i + 1 < list.len() {
                            self.compile_expression(&list[i + 1])?;
                        }
                        arity += 1;
                        i += 2;
                    } else {
                        self.compile_expression(&list[i])?;
                        arity += 1;
                        i += 1;
                    }
                }
                self.emit_symbol_load("defwidget");
                self.emit(OpCode::Call(arity));
                return Ok(());
            }
            if s == "do" {
                return self.compile_block(&list[1..]);
            }
            if s == "set!" && list.len() == 3 {
                return self.compile_set_statement(&list[1], &list[2]);
            }
            if s == super::parser::FUNCTION_FORM {
                return self.compile_field_binding(list);
            }
            if s == "defstate" && list.len() == 3 {
                let Expression::Symbol(name) = &list[1] else {
                    return Err(CompilerError::InvalidArg);
                };
                return self.compile_named_state_definition(name, &list[2]);
            }
            if s == "defscene" && list.len() == 3 {
                let Expression::Symbol(name) = &list[1] else {
                    return Err(CompilerError::InvalidArg);
                };
                return self.compile_named_scene_definition(name, &list[2]);
            }
            if s == "defcustom" {
                return self.compile_custom_definition(list);
            }
            if s == "setopt" && list.len() == 3 {
                return self.compile_set_statement(&list[1], &list[2]);
            }
            if s == "observe" {
                return self.compile_observer_form(&list[1..]);
            }
            if s == "effect" {
                return self.compile_effect_form(&list[1..]);
            }
            if s == "effect-buffer" {
                return self.compile_effect_buffer_form(&list[1..]);
            }
            if s == "def-kind" {
                return self.compile_def_kind_form(list);
            }
            if s == "subtree" {
                return self.compile_subtree_form(&list[1..]);
            }
            if s == "derived" {
                return self.compile_inline_derived(&list[1..]);
            }
            if s == "state" {
                return Err(CompilerError::InvalidArg);
            }
            if s == "let" && list.len() >= 3 {
                return self.compile_let_statement(&list[1], &list[2..]);
            }
        }

        let op = list.first();

        if let Some(op) = op {
            // Auto-quote the value following :material or :shader keywords,
            // since these contain SDF shader expressions (with variables like
            // value_t, x, y) that must not be evaluated at runtime.
            //
            // `def-sequencer` does the same for :tick / :init: the body is a
            // program for the *sequencer* runtime, so it must be captured as data
            // here (in the UI/editor runtime) and shipped, not evaluated locally.
            let is_def_sequencer = matches!(op, Expression::Symbol(s) if s == "def-sequencer");
            let is_def_process = matches!(op, Expression::Symbol(s) if s == "def-process");
            let is_def_accumulator = matches!(op, Expression::Symbol(s) if s == "def-accumulator");
            let is_defchan = matches!(op, Expression::Symbol(s) if s == "defchan");
            // `def-song` (song-mode declarative authoring): the whole body —
            // `(at <beat> :scene n :patterns ((track pat)...))` rows plus
            // :end/:loop — is a declaration for the host, not code, so it is
            // captured as data like def-sequencer's graph mode.
            let is_def_song = matches!(op, Expression::Symbol(s) if s == "def-song");
            // Graph-mode `def-sequencer`: the *entire* body (`:shape`, sequencer-level
            // config, `def-node` and `edges` sub-forms) is a manifest for the sequencer
            // runtime and must be captured as data, not evaluated here. Detected by the
            // presence of a `def-node` sub-form (its absence selects the existing tick
            // mode, whose path below is left untouched). `,x` (Unquote) at the top level
            // still escapes to runtime evaluation, so computed config composes — this is
            // the auto-quasiquote of the whole body.
            let is_graph_sequencer = is_def_sequencer
                && list.iter().skip(1).any(|elem| {
                    matches!(elem, Expression::List(l)
                        if matches!(l.first(), Some(Expression::Symbol(s)) if s == "def-node"))
                });
            let mut quote_next = false;
            let mut quote_next_preserving = false;
            let mut expand_quote_next = false;
            for (i, elem) in list.iter().skip(1).enumerate() {
                if is_graph_sequencer {
                    match elem {
                        Expression::Unquote(inner) => self.compile_expression(inner)?,
                        _ => self.compile_expanded_quoted_expression(elem)?,
                    }
                    continue;
                }
                if quote_next {
                    if expand_quote_next {
                        let ships_executable_body = is_def_sequencer
                            || (is_def_process
                                && matches!(list.get(i), Some(Expression::Keyword(key))
                                    if key == "run" || key == "init" || key.starts_with("on-")));
                        if ships_executable_body {
                            self.compile_expanded_shipped_expression(
                                elem,
                                quote_next_preserving,
                            )?;
                        } else if quote_next_preserving {
                            self.compile_expanded_quoted_expression_preserving_quotes(elem)?;
                        } else {
                            self.compile_expanded_quoted_expression(elem)?;
                        }
                    } else if quote_next_preserving {
                        self.compile_captured_quoted_expression_preserving_quotes(elem)?;
                    } else {
                        self.compile_captured_quoted_expression(elem)?;
                    }
                    quote_next = false;
                    quote_next_preserving = false;
                    expand_quote_next = false;
                    continue;
                }
                if is_def_accumulator && list.len() == 3 && i == 1 {
                    self.compile_captured_quoted_expression(elem)?;
                    continue;
                }
                if is_def_song {
                    self.compile_captured_quoted_expression(elem)?;
                    continue;
                }
                match elem {
                    Expression::Number(c) => {
                        let constant_idx = self.use_constant(*c);
                        self.emit(OpCode::PushConst(constant_idx));
                    }
                    Expression::String(s) => {
                        let str_idx = self.use_string_constant(s);
                        self.emit(OpCode::PushStr(str_idx));
                    }
                    Expression::Symbol(c) => match op {
                        Expression::Symbol(s) if s == "def" && i == 0 => continue,
                        Expression::Symbol(_)
                            if (is_def_process || is_def_accumulator || is_defchan) && i == 0 =>
                        {
                            // Registry auto-qualification (spec §5):
                            // def-process/def-accumulator class names inside
                            // a declared module qualify, so the registry
                            // entry and the constructor native land under
                            // the module's name. defchan channel names stay
                            // flat for now (channels are a separate,
                            // handle-first keyspace).
                            let name = if is_def_process || is_def_accumulator {
                                self.qualify_registration_name(c)
                            } else {
                                c.clone()
                            };
                            let idx = self.use_string_constant(&name);
                            self.emit(OpCode::PushSymbol(idx));
                        }
                        _ => {
                            self.compile_expression(&Expression::Symbol(c.clone()))?;
                        }
                    },
                    Expression::List(l) => {
                        self.compile_list(l)?;
                    }
                    Expression::Keyword(k) => {
                        let idx = self.use_string_constant(k);
                        self.emit(OpCode::PushKeyword(idx));
                        if k == "material" || k == "shader" {
                            quote_next = true;
                        }
                        if is_def_sequencer && (k == "tick" || k == "init") {
                            quote_next = true;
                            quote_next_preserving = true;
                            expand_quote_next = true;
                        }
                        // `:requires (module …)` is a list of module *names* for
                        // the scheduler VM to import before compiling the shipped
                        // tick — data, never a call.
                        if is_def_sequencer && k == "requires" {
                            quote_next = true;
                        }
                        if is_def_process
                            && (k == "in"
                                || k == "out"
                                || k == "state"
                                || k == "every"
                                || k == "phase"
                                || k == "listen"
                                || k == "target"
                                || k == "targets"
                                || k == "seed"
                                || k == "doc"
                                || k == "run"
                                || k == "init"
                                || k.starts_with("on-"))
                        {
                            quote_next = true;
                            expand_quote_next = true;
                        }
                        if is_def_accumulator
                            && (k == "target"
                                || k == "amount"
                                || k == "reset"
                                || k == "range"
                                || k == "mode"
                                || k == "seed"
                                || k == "doc")
                        {
                            quote_next = true;
                        }
                    }
                    Expression::QuoteSymbol(s) => {
                        let idx = self.use_string_constant(s);
                        self.emit(OpCode::PushSymbol(idx));
                    }
                    Expression::QuoteList(items) => {
                        for item in items {
                            self.compile_quoted_expression(item)?;
                        }
                        self.emit(OpCode::MakeList(items.len()));
                    }
                    Expression::Quasiquote(_)
                    | Expression::Unquote(_)
                    | Expression::UnquoteSplicing(_) => {
                        self.compile_expression(elem)?;
                    }
                }
            }
            let arity = list.len() - 1;
            match op {
                Expression::Symbol(s) if s == "+" => self.emit(OpCode::Add(arity)),
                Expression::Symbol(s) if s == "*" => self.emit(OpCode::Mul(arity)),
                Expression::Symbol(s) if s == "-" => self.emit(OpCode::Sub(arity)),
                Expression::Symbol(s) if s == "/" => self.emit(OpCode::Div(arity)),
                Expression::Symbol(s) if s == "min" => self.emit(OpCode::Min(arity)),
                Expression::Symbol(s) if s == "max" => self.emit(OpCode::Max(arity)),
                Expression::Symbol(s) if s == "list" => self.emit(OpCode::MakeList(arity)),
                Expression::Symbol(s) if s == "=" => self.emit(OpCode::Eq),
                Expression::Symbol(s) if s == "<" => self.emit(OpCode::Lt),
                Expression::Symbol(s) if s == ">" => self.emit(OpCode::Gt),
                Expression::Symbol(s) if s == "<=" => self.emit(OpCode::Lte),
                Expression::Symbol(s) if s == ">=" => self.emit(OpCode::Gte),
                Expression::Symbol(s) if s == "def" => {
                    if let Some(Expression::Symbol(s)) = list.get(1) {
                        // A value definition replaces a documented function
                        // of the same name: drop its header.
                        if let Some(global) = self.emit_symbol_store_for_definition(s) {
                            self.definition_headers.push((global, None));
                        }
                        self.emit(OpCode::PushNil);
                    }
                }
                _ => {
                    self.compile_expression(op)?;
                    self.emit(OpCode::Call(arity));
                }
            }
        }
        Ok(())
    }

    fn compile_expression(&mut self, expression: &Expression) -> Result<(), CompilerError> {
        match expression {
            Expression::List(l) => {
                self.compile_list(l)?;
            }
            Expression::Symbol(s) => {
                if s == "true" {
                    self.emit(OpCode::PushBool(true));
                    return Ok(());
                }
                if s == "false" {
                    self.emit(OpCode::PushBool(false));
                    return Ok(());
                }
                if s == "nil" {
                    self.emit(OpCode::PushNil);
                    return Ok(());
                }
                if let Some(node_id) = self.derived_bindings.get(s).copied() {
                    self.emit(OpCode::LoadDerived(node_id));
                    return Ok(());
                }
                // Dot syntax: person.age  →  load person, GetField("age")
                // person.address.city  →  load person, GetField("address"), GetField("city")
                // Module-qualified symbols (`test.mod/foo`) are exempt: the
                // `/` split wins and dots before it are module segments.
                let parts: Vec<&str> = s.splitn(2, '.').collect();
                if parts.len() == 2
                    && !super::modules::is_qualified(s)
                    && !parts[0].is_empty()
                    && !parts[1].is_empty()
                {
                    let fields = parts[1].split('.').collect::<Vec<_>>();
                    if self.reactive_namespaces.contains(parts[0]) {
                        let ns_idx = self.use_string_constant(parts[0]);
                        let field_idx = self.use_string_constant(fields[0]);
                        self.emit(OpCode::LoadReactive(ns_idx, field_idx));
                    } else {
                        if self.removed_namespace_head(parts[0]).is_some() {
                            let message = removed_namespace_message(s, false);
                            if !self.errors.contains(&message) {
                                self.errors.push(message);
                            }
                        }
                        self.emit_symbol_load(parts[0]);
                        let idx = self.use_string_constant(fields[0]);
                        self.emit(OpCode::GetField(idx));
                    }
                    for field in fields.into_iter().skip(1) {
                        let idx = self.use_string_constant(field);
                        self.emit(OpCode::GetField(idx));
                    }
                } else {
                    self.emit_symbol_load(s);
                }
            }
            Expression::Keyword(s) => {
                let idx = self.use_string_constant(s);
                self.emit(OpCode::PushKeyword(idx));
            }
            Expression::Number(n) => {
                let constant_idx = self.use_constant(*n);
                self.emit(OpCode::PushConst(constant_idx));
            }
            Expression::String(s) => {
                let str_idx = self.use_string_constant(s);
                self.emit(OpCode::PushStr(str_idx));
            }
            Expression::QuoteSymbol(s) => {
                let idx = self.use_string_constant(s);
                self.emit(OpCode::PushSymbol(idx));
            }
            Expression::QuoteList(items) => {
                for item in items {
                    self.compile_quoted_expression(item)?;
                }
                self.emit(OpCode::MakeList(items.len()));
            }
            // Runtime templates and macro bodies share one codegen: holes are
            // compiled in the current scope, so `,x` sees locals and upvalues.
            Expression::Quasiquote(inner) => self.compile_quasiquote(inner)?,
            Expression::Unquote(_) | Expression::UnquoteSplicing(_) => {
                // Unquote outside quasiquote is an error.
                return Err(CompilerError::InvalidArg);
            }
        }

        Ok(())
    }

    pub fn compile(&mut self) -> Result<Vec<Chunk>, CompilerError> {
        // A continuation segment (module context injected before compile,
        // see `set_module_context`) already belongs to its unit's module;
        // stamp the entry chunk the way the `(module …)` form re-stamps it
        // in the segment that actually contains the declaration.
        let entry_module = self.declared_module();
        _ = self.new_chunk(Chunk {
            ops: vec![],
            constants: vec![],
            strings: vec![],
            symbols: vec![],
            upvalues: vec![],
            source_symbol: None,
            owner_symbol: None,
            source_file: self.source_file.clone(),
            source_module: entry_module,
            origins: Vec::new(),
            lambda_list: None,
        });
        // A unit's top level is no function's body, whatever chunk came
        // before it.
        self.chunks[self.current_chunk].owner_symbol = None;
        let expressions = std::mem::take(&mut self.expressions);
        for expression in &expressions {
            self.compile_expression(expression)?;
        }
        for (form, idx) in std::mem::take(&mut self.removed_form_uses) {
            if self.defined_globals.contains(&idx) {
                continue;
            }
            let (_, message) = REMOVED_BINDING_FORMS
                .iter()
                .find(|(name, _)| *name == form)
                .expect("a removed form");
            if !self.errors.iter().any(|error| error == message) {
                self.errors.push(message.to_string());
            }
        }
        if !self.errors.is_empty() {
            return Err(CompilerError::Message(self.errors.join("; ")));
        }
        Ok(std::mem::take(&mut self.chunks))
    }
}
