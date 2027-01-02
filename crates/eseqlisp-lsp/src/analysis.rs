//! One file, read on its own: what it defines, imports and exports, and
//! every name it uses with the local it is bound to, if any. Names that are
//! not local are left for the workspace to resolve.

use crate::syntax::{self, LineIndex, SyntaxError};
use crate::workspace::base_name;
use eseqlisp::lang::def_header;
use eseqlisp::parser::{Expr, ExprKind, Expression};

pub type Span = (usize, usize);

/// Forms the compiler handles itself (`Compiler::compile_list`).
pub const SPECIAL_FORMS: &[(&str, &str, &str)] = &[
    ("def", "(def name value) | (def name (args…) body…)", "Define a global value or function."),
    ("defmacro", "(defmacro name (args… [&rest r]) body)", "Define a macro. One body form; quasiquote works only inside it."),
    ("defstate", "(defstate name init)", "A reactive cell: read it bare, write it with `set!`. Survives hot reload."),
    ("defscene", "(defscene name default)", "A reactive cell saved with each pattern."),
    ("defcustom", "(defcustom name default :type t :doc \"…\" [:min :max :step :choices])", "A user-customizable setting."),
    ("setopt", "(setopt name value)", "Set a `defcustom`."),
    ("defwidget", "(defwidget name :width w :height h :state (s…) :shader sdf-expr)", "Define a shader widget."),
    ("def-kind", "(def-kind name [:key (…)] [:host (…)] [:state (…)] [:view f] …)", "Define a kind: typed instances whose fields are read with dots."),
    ("def-process", "(def-process name :doc \"…\" :in (…) [:out (…)] [:state (…)] :run body)", "Define a step process (runs in the scheduler)."),
    ("def-accumulator", "(def-accumulator name :target t :amount (…) …)", "Define an accumulator process."),
    ("def-sequencer", "(def-sequencer \"name\" :resolution :16 [:init body] :tick body …)", "Define a generative sequencer (runs in the scheduler)."),
    ("def-node", "(def-node name …)", "A node of a graph `def-sequencer`."),
    ("def-song", "(def-song …)", "Declare a song arrangement."),
    ("defchan", "(defchan name [init])", "Define a channel."),
    ("module", "(module a.b)", "Declare this file's module. One per file."),
    ("import", "(import a.b [:as x] [:refer (s…)])", "Load a module once and bind an alias or names from it."),
    ("export", "(export s…)", "Make names public. A module's definitions are private otherwise."),
    ("override", "(override m/f (args…) body…) | (override m/f :around (original args…) body…)", "Replace or wrap another module's definition; survives its reload."),
    ("remove-override", "(remove-override m/f)", "Remove the overrides of a definition."),
    ("disable-override", "(disable-override m/f)", "Turn an override off without removing it."),
    ("enable-override", "(enable-override m/f)", "Turn an override back on."),
    ("disable-module-overrides", "(disable-module-overrides m)", "Turn off every override a module made."),
    ("enable-module-overrides", "(enable-module-overrides m)", "Turn a module's overrides back on."),
    ("lambda", "(lambda (args…) body…)", "A function. `|a b| body` is the short form."),
    ("let", "(let ((a 1) (b 2)) body…)", "Bind locals in order; later values see earlier names."),
    ("if", "(if cond then [else])", "`false`, `nil`, `0`, `\"\"` and `()` are false."),
    ("match", "(match value p1 e1 … _ default)", "The first pattern equal to the value picks the result."),
    ("and", "(and a b …)", "Short-circuit and."),
    ("or", "(or a b …)", "Short-circuit or."),
    ("do", "(do e1 e2 …)", "Run forms in order; yields the last."),
    ("set!", "(set! place value)", "Write a variable or a dotted field."),
    ("->", "(-> x (f a) g)", "Thread a value through calls as the first argument."),
    ("->>", "(->> x (f a) g)", "Thread a value through calls as the last argument."),
    ("quote", "'x", "The form itself, unevaluated."),
    ("function", "#'t.volume", "A binding to a field, for hot widget props."),
    ("eval", "(eval \"source\")", "Evaluate source text."),
    ("derived", "(derived body…)", "A memoized value, recomputed when what it read changes."),
    ("state", "(def name (state init))", "A reactive cell."),
    ("observe", "(observe body…)", "Run a side effect again whenever what it read changes."),
    ("effect", "(effect body…)", "Render a view in the current buffer."),
    ("effect-buffer", "(effect-buffer \"*name*\" body)", "Render a view in a named buffer."),
    ("subtree", "(subtree :key k body)", "A part of a view that reruns on its own."),
    ("+", "(+ a b …)", "Add."),
    ("-", "(- a b …)", "Subtract; one argument negates."),
    ("*", "(* a b …)", "Multiply."),
    ("/", "(/ a b …)", "Divide."),
    ("min", "(min a b …)", "The smallest argument."),
    ("max", "(max a b …)", "The largest argument."),
    ("=", "(= a b)", "Structural equality, with no numeric coercion."),
    ("<", "(< a b)", "Less than."),
    ("<=", "(<= a b)", "At most."),
    (">", "(> a b)", "Greater than."),
    (">=", "(>= a b)", "At least."),
    ("defsynth-ui", "(defsynth-ui body…)", "The root of an instrument's panel."),
    ("defeffect-ui", "(defeffect-ui body…)", "The root of an audio effect's panel."),
    ("def-midi-fx-ui", "(def-midi-fx-ui body…)", "The root of a MIDI effect's panel."),
    ("defsequencer-ui", "(defsequencer-ui body…)", "The root of a sequencer's panel."),
    ("true", "true", "Boolean true."),
    ("false", "false", "Boolean false."),
    ("nil", "nil", "No value."),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefKind {
    Function,
    Value,
    Macro,
    State,
    Widget,
    Kind,
    Process,
    Hook,
    /// The first argument of a top-level form nothing else claims, such as
    /// `(sig name …)`: if that form is a macro, it likely defines the name.
    Possible,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub span: Span,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct Def {
    pub name: String,
    pub kind: DefKind,
    pub form: Span,
    pub span: Span,
    pub signature: String,
    pub doc: Option<String>,
    /// Fewest and most arguments; no most with `&rest` or `&key`.
    pub arity: Option<(usize, Option<usize>)>,
    pub keys: Vec<String>,
    pub fields: Vec<Field>,
    /// For [`DefKind::Possible`], the head of the defining form.
    pub via: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Local {
    pub name: String,
    pub span: Span,
    pub scope: Span,
    /// The function called for its value: `track` for `(t (track 0))`.
    pub init_head: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Ref {
    /// As written, field path included.
    pub name: String,
    pub span: Span,
    pub local: Option<usize>,
    /// Argument count when this is the head of an ordinary call.
    pub args: Option<usize>,
    /// The call this sits in, as an index into `refs`.
    pub parent: Option<usize>,
    /// Captured as data, or run by another runtime: never diagnosed.
    pub quiet: bool,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub module: String,
    pub span: Span,
    pub alias: Option<String>,
    pub refers: Vec<(String, Span)>,
}

pub struct FileIndex {
    pub text: String,
    pub lines: LineIndex,
    pub forms: Vec<Expr>,
    pub module: Option<(String, Span)>,
    pub imports: Vec<Import>,
    pub exports: Vec<(String, Span)>,
    pub defs: Vec<Def>,
    pub locals: Vec<Local>,
    pub refs: Vec<Ref>,
    pub errors: Vec<SyntaxError>,
}

impl FileIndex {
    pub fn new(text: String) -> Self {
        let parsed = syntax::parse(&text);
        let mut walker = Walker {
            file: FileIndex {
                lines: LineIndex::new(&text),
                text,
                forms: Vec::new(),
                module: None,
                imports: Vec::new(),
                exports: Vec::new(),
                defs: Vec::new(),
                locals: Vec::new(),
                refs: Vec::new(),
                errors: parsed.errors,
            },
            scope: Vec::new(),
            parent: None,
            quiet: false,
        };
        for form in &parsed.forms {
            walker.top_level(form);
        }
        walker.file.forms = parsed.forms;
        walker.file
    }

    pub fn ref_at(&self, offset: usize) -> Option<(usize, &Ref)> {
        self.refs.iter().enumerate().find(|(_, r)| r.span.0 <= offset && offset <= r.span.1)
    }

    /// Locals visible at `offset`, innermost first, shadowed ones left out.
    pub fn locals_at(&self, offset: usize) -> Vec<&Local> {
        let mut seen = std::collections::HashSet::new();
        self.locals
            .iter()
            .rev()
            .filter(|local| local.scope.0 <= offset && offset <= local.scope.1)
            .filter(|local| seen.insert(local.name.as_str()))
            .collect()
    }

    /// The lists around `offset`, outermost first.
    pub fn enclosing(&self, offset: usize) -> Vec<&Expr> {
        let mut path = Vec::new();
        let mut level: Vec<&Expr> = self.forms.iter().collect();
        while let Some(found) = level.iter().copied().find(|e| {
            let (start, end) = span(e);
            let closed = self.text.as_bytes().get(end.wrapping_sub(1)) == Some(&b')');
            start < offset && (offset < end || (offset == end && !closed)) && !children(e).is_empty()
                || matches!(&e.kind, ExprKind::List(items) if items.is_empty() && start < offset && offset < end)
        }) {
            path.push(found);
            level = children(found);
        }
        path
    }
}

pub fn span(e: &Expr) -> Span {
    (e.origin.primary_span.start_byte, e.origin.primary_span.end_byte)
}

pub fn symbol(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Symbol(name) => Some(name),
        _ => None,
    }
}

pub fn children(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::List(items) | ExprKind::QuoteList(items) => items.iter().collect(),
        ExprKind::Quasiquote(inner) | ExprKind::Unquote(inner) | ExprKind::UnquoteSplicing(inner) => vec![inner],
        _ => Vec::new(),
    }
}

/// The value after `:key` in a form.
pub fn slot<'a>(items: &'a [Expr], key: &str) -> Option<&'a Expr> {
    items.windows(2).find_map(|pair| match &pair[0].kind {
        ExprKind::Keyword(name) if name == key => Some(&pair[1]),
        _ => None,
    })
}

struct Walker {
    file: FileIndex,
    /// Locals in scope, innermost last, as indices into `file.locals`.
    scope: Vec<usize>,
    parent: Option<usize>,
    quiet: bool,
}

impl Walker {
    fn top_level(&mut self, form: &Expr) {
        if let ExprKind::List(items) = &form.kind
            && let Some(head) = items.first().and_then(symbol)
        {
            match head {
                "module" => {
                    if let Some(name) = items.get(1).and_then(symbol) {
                        self.file.module.get_or_insert((name.to_string(), span(&items[1])));
                    }
                }
                "export" => {
                    for item in &items[1..] {
                        if let Some(name) = symbol(item) {
                            self.file.exports.push((name.to_string(), span(item)));
                        }
                    }
                }
                "import" => self.import(items),
                _ => {
                    if let (false, Some(name)) = (is_definer(head), items.get(1).and_then(symbol)) {
                        let def = self.def(name, DefKind::Possible, form, &items[1], items);
                        self.file.defs.push(Def { via: Some(head.to_string()), ..def });
                    }
                }
            }
        }
        self.walk(form);
    }

    fn import(&mut self, items: &[Expr]) {
        let Some(module) = items.get(1).and_then(symbol) else { return };
        let refers = match slot(items, "refer").map(|list| &list.kind) {
            Some(ExprKind::List(names)) => {
                names.iter().filter_map(|name| Some((symbol(name)?.to_string(), span(name)))).collect()
            }
            _ => Vec::new(),
        };
        self.file.imports.push(Import {
            module: module.to_string(),
            span: span(&items[1]),
            alias: slot(items, "as").and_then(symbol).map(str::to_string),
            refers,
        });
    }

    fn def(&self, name: &str, kind: DefKind, form: &Expr, name_expr: &Expr, items: &[Expr]) -> Def {
        let form_span = span(form);
        Def {
            name: name.to_string(),
            kind,
            form: form_span,
            span: span(name_expr),
            signature: name.to_string(),
            doc: def_header::form_doc_text(items)
                .or_else(|| def_header::comment_block_above(&self.file.text, form_span.0)),
            arity: None,
            keys: Vec::new(),
            fields: Vec::new(),
            via: None,
        }
    }

    fn walk_quiet(&mut self, e: &Expr) {
        let before = std::mem::replace(&mut self.quiet, true);
        self.walk(e);
        self.quiet = before;
    }

    fn walk(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Symbol(name) => {
                self.reference(name, span(e), None);
            }
            ExprKind::List(items) => self.walk_list(e, items),
            ExprKind::Quasiquote(inner) => self.template(inner),
            ExprKind::Unquote(inner) | ExprKind::UnquoteSplicing(inner) => self.walk(inner),
            _ => {}
        }
    }

    /// Quasiquoted code: its names are looked up where the macro is used, so
    /// they are references worth finding but not worth diagnosing.
    fn template(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Symbol(name) => {
                let before = std::mem::replace(&mut self.quiet, true);
                let scope = std::mem::take(&mut self.scope);
                self.reference(name, span(e), None);
                self.scope = scope;
                self.quiet = before;
            }
            ExprKind::Unquote(inner) | ExprKind::UnquoteSplicing(inner) => self.walk(inner),
            _ => children(e).into_iter().for_each(|child| self.template(child)),
        }
    }

    fn reference(&mut self, name: &str, at: Span, args: Option<usize>) -> Option<usize> {
        // `|x|` and `#'` heads are not in the source under that name.
        if self.file.text.get(at.0..at.1) != Some(name) || name == "_" || name.starts_with('&') {
            return None;
        }
        let base = base_name(name);
        let local = [name, base].into_iter().find_map(|wanted| {
            self.scope.iter().rev().copied().find(|&index| self.file.locals[index].name == wanted)
        });
        self.file.refs.push(Ref {
            name: name.to_string(),
            span: at,
            local,
            args,
            parent: self.parent,
            quiet: self.quiet,
        });
        Some(self.file.refs.len() - 1)
    }

    fn is_local(&self, name: &str) -> bool {
        self.scope.iter().any(|&index| self.file.locals[index].name == name)
    }

    fn bind(&mut self, name: &str, at: Span, scope: Span, init: Option<&Expr>) {
        let init_head = init.and_then(|init| match &init.kind {
            ExprKind::List(items) => items.first().and_then(symbol).map(str::to_string),
            _ => None,
        });
        self.file.locals.push(Local { name: name.to_string(), span: at, scope, init_head });
        self.scope.push(self.file.locals.len() - 1);
    }

    /// Binds a name, or every name in a destructuring pattern.
    fn bind_pattern(&mut self, pattern: &Expr, scope: Span, init: Option<&Expr>) {
        match &pattern.kind {
            ExprKind::Symbol(name) => self.bind(name, span(pattern), scope, init),
            ExprKind::List(items) => items.iter().for_each(|item| self.bind_pattern(item, scope, None)),
            _ => {}
        }
    }

    /// Binds a lambda list; returns its arity and `&key` names.
    fn params(&mut self, args: &[Expr], scope: Span) -> ((usize, Option<usize>), Vec<String>) {
        let (mut required, mut optional, mut open) = (0, 0, false);
        let mut keys = Vec::new();
        let mut section = "";
        for arg in args {
            if let Some(marker) = symbol(arg).filter(|name| name.starts_with('&')) {
                section = marker;
                open |= matches!(marker, "&rest" | "&key");
                continue;
            }
            let name = match (&arg.kind, section) {
                (ExprKind::List(items), "&optional" | "&key") => {
                    items.iter().skip(1).for_each(|default| self.walk(default));
                    let Some(name) = items.first() else { continue };
                    name
                }
                _ => arg,
            };
            self.bind_pattern(name, scope, None);
            match section {
                "" => required += 1,
                "&optional" => optional += 1,
                "&key" => keys.extend(symbol(name).map(|name| format!(":{name}"))),
                _ => {}
            }
        }
        ((required, (!open).then_some(required + optional)), keys)
    }

    fn function(&mut self, args: &Expr, body: &[Expr], scope: Span) -> ((usize, Option<usize>), Vec<String>) {
        let depth = self.scope.len();
        let shape = match &args.kind {
            ExprKind::List(args) => self.params(args, scope),
            _ => ((0, None), Vec::new()),
        };
        body.iter().for_each(|form| self.walk(form));
        self.scope.truncate(depth);
        shape
    }

    fn walk_list(&mut self, e: &Expr, items: &[Expr]) {
        let Some(head) = items.first() else { return };
        let Some(name) = symbol(head) else {
            items.iter().for_each(|item| self.walk(item));
            return;
        };
        let shadowed = self.is_local(name);
        let special = SPECIAL_FORMS.iter().any(|(form, _, _)| *form == name);
        let args = (!shadowed && !special).then_some(items.len() - 1);
        let head_ref = self.reference(name, span(head), args);
        let outer = self.parent;
        self.parent = head_ref.or(outer);
        if shadowed {
            items[1..].iter().for_each(|item| self.walk(item));
        } else {
            self.walk_form(e, name, items);
        }
        self.parent = outer;
    }

    fn walk_form(&mut self, e: &Expr, head: &str, items: &[Expr]) {
        let whole = span(e);
        match head {
            "module" | "export" | "import" | "quote" | "disable-module-overrides" | "enable-module-overrides" => {}
            "def" | "defmacro" => self.definition(e, head, items),
            "defstate" | "defscene" | "defcustom" => {
                if let Some(name) = items.get(1).and_then(symbol) {
                    let def = self.def(name, DefKind::State, e, &items[1], items);
                    self.file.defs.push(def);
                }
                items.iter().skip(2).for_each(|item| self.walk(item));
            }
            "lambda" => {
                if let Some(args) = items.get(1) {
                    self.function(args, &items[2..], whole);
                }
            }
            "let" => {
                let depth = self.scope.len();
                if let Some(ExprKind::List(bindings)) = items.get(1).map(|list| &list.kind) {
                    for binding in bindings {
                        let ExprKind::List(pair) = &binding.kind else { continue };
                        pair.iter().skip(1).for_each(|value| self.walk(value));
                        if let Some(name) = pair.first() {
                            self.bind_pattern(name, (span(binding).1, whole.1), pair.get(1));
                        }
                    }
                }
                items.iter().skip(2).for_each(|form| self.walk(form));
                self.scope.truncate(depth);
            }
            "override" => {
                let Some(target) = items.get(1) else { return };
                self.walk(target);
                let rest = match items.get(2).map(|item| &item.kind) {
                    Some(ExprKind::Keyword(_)) => &items[3..],
                    _ => &items[2..],
                };
                match rest {
                    [only] => self.walk(only),
                    [args, body @ ..] => {
                        self.function(args, body, whole);
                    }
                    [] => {}
                }
            }
            "cond" => {
                for clause in &items[1..] {
                    children(clause)
                        .into_iter()
                        .filter(|form| symbol(form) != Some("else"))
                        .for_each(|form| self.walk(form));
                }
            }
            "->" | "->>" => {
                for stage in &items[1..] {
                    let first = self.file.refs.len();
                    self.walk(stage);
                    // The threaded value is one more argument than is written.
                    if let (ExprKind::List(_), Some(call)) = (&stage.kind, self.file.refs.get_mut(first)) {
                        call.args = None;
                    }
                }
            }
            "defwidget" => {
                if let Some(name) = items.get(1).and_then(symbol) {
                    let mut def = self.def(name, DefKind::Widget, e, &items[1], items);
                    if let Some(state) = slot(items, "state") {
                        def.keys = children(state)
                            .into_iter()
                            .filter_map(|entry| symbol(entry).or_else(|| children(entry).first().and_then(|e| symbol(e))))
                            .map(|name| format!(":{name}"))
                            .collect();
                    }
                    def.signature = keyword_signature(name, &def.keys);
                    self.file.defs.push(def);
                }
                items.iter().skip(2).for_each(|item| self.walk_quiet(item));
            }
            "def-kind" => self.kind(e, items),
            "def-process" | "def-accumulator" | "defchan" => {
                if let Some(name) = items.get(1).and_then(symbol) {
                    let mut def = self.def(name, DefKind::Process, e, &items[1], items);
                    if let Some(inputs) = slot(items, "in") {
                        def.keys = children(inputs)
                            .into_iter()
                            .filter_map(|input| children(input).first().and_then(|e| symbol(e)).map(|n| format!(":{n}")))
                            .collect();
                    }
                    def.signature = keyword_signature(name, &def.keys);
                    self.file.defs.push(def);
                }
                items.iter().skip(2).for_each(|item| self.walk_quiet(item));
            }
            "def-sequencer" | "def-song" | "def-node" => items[1..].iter().for_each(|item| self.walk_quiet(item)),
            "defhook" => {
                if let Some((ExprKind::String(name), at)) = items.get(1).map(|item| (&item.kind, item)) {
                    let mut def = self.def(name, DefKind::Hook, e, at, items);
                    def.signature = format!("({name} …)");
                    self.file.defs.push(def);
                }
            }
            "bind-key" | "mode-bind-key" => {
                // Handlers are named by string.
                if let Some(ExprKind::String(name)) = items.last().map(|item| &item.kind) {
                    let (start, end) = span(items.last().expect("has a last"));
                    if end - start == name.len() + 2 {
                        let before = std::mem::replace(&mut self.quiet, true);
                        self.reference(name, (start + 1, end - 1), None);
                        self.quiet = before;
                    }
                }
                items[1..].iter().for_each(|item| self.walk(item));
            }
            _ => {
                let mut captured = false;
                for item in &items[1..] {
                    if captured { self.walk_quiet(item) } else { self.walk(item) }
                    captured = matches!(&item.kind, ExprKind::Keyword(key) if key == "shader" || key == "material");
                }
            }
        }
    }

    fn definition(&mut self, e: &Expr, head: &str, items: &[Expr]) {
        let Some(name) = items.get(1).and_then(symbol) else { return };
        let mut def = self.def(name, DefKind::Value, e, &items[1], items);
        let function = match items.get(2).map(|args| &args.kind) {
            Some(ExprKind::List(args)) if items.len() > 3 => Some(args),
            _ => None,
        };
        let Some(args) = function else {
            self.file.defs.push(def);
            items.iter().skip(2).for_each(|item| self.walk(item));
            return;
        };
        def.kind = if head == "def" { DefKind::Function } else { DefKind::Macro };
        def.signature = signature(&self.file.text, name, args);
        let mut header = 0;
        if head == "def" {
            let args: Vec<Expression> = args.iter().map(Expr::to_legacy).collect();
            let body: Vec<Expression> = items[3..].iter().map(Expr::to_legacy).collect();
            match def_header::split_header(name, &args, &body) {
                Ok(split) => header = split.map_or(0, |(_, body_start)| body_start),
                Err(message) => {
                    let (start, end) = def.span;
                    self.file.errors.push(SyntaxError { start, end, message });
                }
            }
        }
        // Registered before the body is walked, so order follows the source.
        let index = self.file.defs.len();
        self.file.defs.push(def);

        // `:choices themes` and friends name functions in the header.
        let (header, body) = items[3..].split_at(header);
        header.iter().for_each(|item| self.walk_quiet(item));
        let (arity, keys) = self.function(&items[2], body, span(e));
        self.file.defs[index].arity = Some(arity);
        self.file.defs[index].keys = keys;
    }

    fn kind(&mut self, e: &Expr, items: &[Expr]) {
        if let Some(name) = items.get(1).and_then(symbol) {
            let mut def = self.def(name, DefKind::Kind, e, &items[1], items);
            for group in ["key", "host", "state", "document"] {
                let Some(fields) = slot(items, group) else { continue };
                for field in children(fields) {
                    let (name, rest) = match &field.kind {
                        ExprKind::Symbol(_) => (field, &[][..]),
                        ExprKind::List(parts) if !parts.is_empty() => (&parts[0], &parts[1..]),
                        _ => continue,
                    };
                    let Some(text) = symbol(name) else { continue };
                    let detail = match (rest.first(), rest.last()) {
                        (Some(first), Some(last)) => &self.file.text[span(first).0..span(last).1],
                        _ => "",
                    };
                    def.fields.push(Field { name: text.to_string(), span: span(name), detail: detail.to_string() });
                }
            }
            if let Some(key) = slot(items, "key") {
                def.signature = match &key.kind {
                    ExprKind::List(keys) if !keys.is_empty() => signature(&self.file.text, name, keys),
                    _ => name.to_string(),
                };
            }
            self.file.defs.push(def);
        }
        items.iter().skip(2).for_each(|item| self.walk_quiet(item));
    }
}

fn is_definer(head: &str) -> bool {
    matches!(
        head,
        "def" | "defmacro" | "defstate" | "defscene" | "defcustom" | "defwidget" | "def-kind" | "def-process"
            | "def-accumulator" | "defchan" | "set!" | "setopt" | "override" | "remove-override"
            | "disable-override" | "enable-override" | "do" | "let" | "if"
    )
}

fn keyword_signature(name: &str, keys: &[String]) -> String {
    format!("({name}{})", keys.iter().map(|key| format!(" {key} …")).collect::<String>())
}

fn signature(text: &str, name: &str, args: &[Expr]) -> String {
    let args = args.iter().map(|arg| {
        let (start, end) = span(arg);
        text[start..end].split_whitespace().collect::<Vec<_>>().join(" ")
    });
    format!("({})", std::iter::once(name.to_string()).chain(args).collect::<Vec<_>>().join(" "))
}
