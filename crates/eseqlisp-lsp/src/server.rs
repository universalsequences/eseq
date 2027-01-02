//! The protocol: JSON-RPC over stdio, one request at a time. Requests take
//! milliseconds, so there is nothing to gain from answering out of order.
//! Diagnostics cover every open file, so they wait for a pause in the typing.

use crate::analysis::{Def, DefKind, SPECIAL_FORMS, Span, children, span, symbol};
use crate::natives::COMMON_PROPS;
use crate::syntax::LineIndex;
use crate::workspace::{Target, Workspace, base_name, is_dgenlisp};
use crate::{find_repo, user_root};
use eseqlisp::parser::{Expr, ExprKind};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

const MAX_COMPLETIONS: usize = 400;
const MAX_SYMBOLS: usize = 300;
const TYPING_PAUSE: Duration = Duration::from_millis(100);

pub fn run() -> i32 {
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Some(message) = read_message(&mut input) {
            if sender.send(message).is_err() {
                break;
            }
        }
    });
    let mut output = io::stdout().lock();
    let mut server: Option<Server> = None;
    let mut shutting_down = false;
    loop {
        let stale = server.as_mut().filter(|server| server.stale);
        let message = match stale {
            None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(_) => messages.recv_timeout(TYPING_PAUSE),
        };
        let message = match (message, stale) {
            (Ok(message), _) => message,
            (Err(RecvTimeoutError::Timeout), Some(server)) => {
                for update in server.publish_all() {
                    if write_message(&mut output, &update).is_err() {
                        return 1;
                    }
                }
                continue;
            }
            (Err(_), _) => break,
        };
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let id = message.get("id").cloned();
        let replies = match (method, &mut server) {
            ("initialize", _) => {
                server = Some(Server::new(params));
                vec![respond(id, Ok(capabilities()))]
            }
            ("shutdown", _) => {
                shutting_down = true;
                vec![respond(id, Ok(Value::Null))]
            }
            ("exit", _) => return i32::from(!shutting_down),
            (_, None) if id.is_some() => vec![respond(id, Err((-32002, "not initialized")))],
            (_, None) => Vec::new(),
            (_, Some(server)) => match id {
                Some(id) => vec![respond(Some(id), server.request(method, params))],
                None => server.notification(method, params),
            },
        };
        for reply in replies {
            if write_message(&mut output, &reply).is_err() {
                return 1;
            }
        }
    }
    i32::from(!shutting_down)
}

fn read_message(input: &mut impl BufRead) -> Option<Value> {
    loop {
        let mut length = 0;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().ok()?;
            }
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body).ok()?;
        match serde_json::from_slice(&body) {
            Ok(message) => return Some(message),
            Err(error) => eprintln!("eseqlisp-lsp: unreadable message: {error}"),
        }
    }
}

fn write_message(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}

type Reply = Result<Value, (i32, &'static str)>;

fn respond(id: Option<Value>, result: Reply) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    }
}

fn capabilities() -> Value {
    json!({
        "capabilities": {
            "textDocumentSync": {"openClose": true, "change": 2, "save": true},
            "completionProvider": {"triggerCharacters": [":", "/", "."]},
            "signatureHelpProvider": {"triggerCharacters": [" ", "("]},
            "hoverProvider": true,
            "definitionProvider": true,
            "referencesProvider": true,
            "documentHighlightProvider": true,
            "documentSymbolProvider": true,
            "workspaceSymbolProvider": true,
        },
        "serverInfo": {"name": "eseqlisp-lsp", "version": env!("CARGO_PKG_VERSION")},
    })
}

pub struct Server {
    pub workspace: Workspace,
    /// An edit has not been reported on yet.
    pub stale: bool,
}

impl Server {
    fn new(params: &Value) -> Self {
        let root = params["rootUri"].as_str().and_then(uri_to_path);
        let repo = find_repo(root.as_deref());
        let mut extra: Vec<PathBuf> = user_root().into_iter().collect();
        if let Some(root) = root
            && repo.as_ref() != Some(&root)
            && !extra.iter().any(|dir| root.starts_with(dir))
            // A project elsewhere, but never the whole home directory.
            && std::env::var_os("HOME").is_none_or(|home| !Path::new(&home).starts_with(&root))
            && repo.as_ref().is_none_or(|repo| !root.starts_with(repo))
        {
            extra.push(root);
        }
        Self { workspace: Workspace::new(repo.as_deref(), extra), stale: false }
    }

    /// Applies an edit. Its diagnostics follow from [`Self::publish_all`].
    pub fn notification(&mut self, method: &str, params: &Value) -> Vec<Value> {
        let Some(path) = params["textDocument"]["uri"].as_str().and_then(uri_to_path) else { return Vec::new() };
        if is_dgenlisp(&path) {
            return Vec::new();
        }
        match method {
            "textDocument/didOpen" => {
                let text = params["textDocument"]["text"].as_str().unwrap_or_default();
                self.workspace.refresh();
                self.workspace.set_text(&path, text.to_string());
            }
            "textDocument/didChange" => {
                let Some(file) = self.workspace.files.get(&path) else { return Vec::new() };
                let mut text = file.text.clone();
                for change in params["contentChanges"].as_array().into_iter().flatten() {
                    let new = change["text"].as_str().unwrap_or_default();
                    match change.get("range").filter(|range| !range.is_null()) {
                        None => text = new.to_string(),
                        Some(range) => {
                            // Each change is against the text after the last.
                            let lines = LineIndex::new(&text);
                            let start = offset(&lines, &text, &range["start"]);
                            let end = offset(&lines, &text, &range["end"]).max(start);
                            text.replace_range(start..end, new);
                        }
                    }
                }
                self.workspace.set_text(&path, text);
            }
            // Picks up files a branch switch or another editor changed.
            "textDocument/didSave" => self.workspace.refresh(),
            "textDocument/didClose" => {
                self.workspace.close(&path);
                self.stale = true;
                return vec![publish(&path, Vec::new())];
            }
            _ => return Vec::new(),
        }
        self.stale = true;
        Vec::new()
    }

    /// An edit can break or fix its dependents, so every open file reports.
    pub fn publish_all(&mut self) -> Vec<Value> {
        self.stale = false;
        self.workspace
            .open
            .iter()
            .map(|path| {
                let diagnostics = self.workspace.diagnostics(path).into_iter().map(|d| {
                    json!({
                        "range": self.range(path, d.span),
                        "severity": d.severity as i32,
                        "source": "eseqlisp",
                        "message": d.message,
                    })
                });
                publish(path, diagnostics.collect())
            })
            .collect()
    }

    pub fn request(&self, method: &str, params: &Value) -> Reply {
        if method == "workspace/symbol" {
            return Ok(self.workspace_symbols(params["query"].as_str().unwrap_or_default()));
        }
        let handler = match method {
            "textDocument/completion" => Self::completion,
            "textDocument/signatureHelp" => Self::signature_help,
            "textDocument/hover" => Self::hover,
            "textDocument/definition" => Self::definition,
            "textDocument/references" => Self::references,
            "textDocument/documentHighlight" => Self::highlights,
            "textDocument/documentSymbol" => Self::document_symbols,
            _ => return Err((-32601, "method not supported")),
        };
        let path = params["textDocument"]["uri"].as_str().and_then(uri_to_path);
        let Some((path, file)) = path.and_then(|path| self.workspace.files.get(&path).map(|file| (path, file))) else {
            return Ok(Value::Null);
        };
        let at = offset(&file.lines, &file.text, &params["position"]);
        Ok(handler(self, &path, at, params))
    }

    fn range(&self, path: &Path, span: Span) -> Value {
        match self.workspace.files.get(path) {
            Some(file) => range(&file.lines, &file.text, span),
            None => range(&LineIndex::new(""), "", (0, 0)),
        }
    }

    fn location(&self, path: &Path, span: Span) -> Value {
        json!({"uri": path_to_uri(path), "range": self.range(path, span)})
    }

    // ── Navigation ──

    fn definition(&self, path: &Path, at: usize, _: &Value) -> Value {
        if let Some(fields) = self.field_at(path, at) {
            let fields = fields.into_iter().map(|(file, def, index)| self.location(file, def.fields[index].span));
            return Value::Array(fields.collect());
        }
        let file = &self.workspace.files[path];
        if let Some(import) = file.imports.iter().find(|import| import.span.0 <= at && at <= import.span.1) {
            return match self.workspace.module_file(&import.module) {
                Some(found) => {
                    let span = self.workspace.files[found].module.as_ref().map_or((0, 0), |(_, span)| *span);
                    self.location(found, span)
                }
                None => Value::Null,
            };
        }
        match self.workspace.target_at(path, at) {
            Some((_, Target::Local(index))) => self.location(path, file.locals[index].span),
            Some((_, Target::Def(found, index))) => {
                self.location(&found, self.workspace.files[&found].defs[index].span)
            }
            Some((_, Target::Native(name))) => {
                let source = self.workspace.natives.get(&name).and_then(|native| native.source.as_ref());
                let Some((found, span)) = source else { return Value::Null };
                let text = std::fs::read_to_string(found).unwrap_or_default();
                let lines = LineIndex::new(&text);
                json!({"uri": path_to_uri(found), "range": range(&lines, &text, *span)})
            }
            _ => Value::Null,
        }
    }

    fn references(&self, path: &Path, at: usize, params: &Value) -> Value {
        let Some((_, target)) = self.workspace.target_at(path, at) else { return Value::Null };
        let declaration = params["context"]["includeDeclaration"].as_bool().unwrap_or(true);
        let found = self.workspace.references(path, &target, declaration);
        Value::Array(found.into_iter().map(|(path, span)| self.location(&path, span)).collect())
    }

    fn highlights(&self, path: &Path, at: usize, _: &Value) -> Value {
        let Some((_, target)) = self.workspace.target_at(path, at) else { return Value::Null };
        let found = self.workspace.references(path, &target, true);
        let here = found.into_iter().filter(|(file, _)| file == path);
        Value::Array(here.map(|(path, span)| json!({"range": self.range(&path, span)})).collect())
    }

    /// The field under the cursor in `t.volume`, in each kind it may be of.
    fn field_at(&self, path: &Path, at: usize) -> Option<Vec<(&PathBuf, &Def, usize)>> {
        let file = &self.workspace.files[path];
        let (_, r) = file.ref_at(at)?;
        let base = base_name(&r.name);
        if at <= r.span.0 + base.len() || base == r.name {
            return None;
        }
        let path_text = &r.name[base.len() + 1..];
        let cursor = (at - r.span.0 - base.len() - 1).min(path_text.len());
        let end = path_text[cursor..].find('.').map_or(path_text.len(), |dot| cursor + dot);
        let (start, name) = match path_text[..end].rfind('.') {
            Some(dot) => (dot + 1, &path_text[dot + 1..end]),
            None => (0, &path_text[..end]),
        };
        // Only the first field's owner can be known; later ones may be any.
        let local = r.local.map(|index| &file.locals[index]);
        let owners = if start == 0 { self.workspace.fields_of(path, base, local) } else { self.workspace.fields_of(path, "", None) };
        let found: Vec<_> = owners.into_iter().filter(|(_, def, index)| def.fields[*index].name == name).collect();
        (!found.is_empty()).then_some(found)
    }

    // ── Symbols ──

    fn document_symbols(&self, path: &Path, _: usize, _: &Value) -> Value {
        let defs = self.workspace.files[path].defs.iter().filter(|def| def.kind != DefKind::Possible);
        Value::Array(
            defs.map(|def| {
                json!({
                    "name": def.name,
                    "kind": symbol_kind(def.kind),
                    "range": self.range(path, def.form),
                    "selectionRange": self.range(path, def.span),
                })
            })
            .collect(),
        )
    }

    fn workspace_symbols(&self, query: &str) -> Value {
        let query = query.to_lowercase();
        let mut found: Vec<(&PathBuf, Option<&str>, &Def)> = Vec::new();
        for (path, file) in &self.workspace.files {
            let module = file.module.as_ref().map(|(module, _)| module.as_str());
            let defs = file.defs.iter().filter(|def| def.kind != DefKind::Possible);
            found.extend(defs.filter(|def| def.name.to_lowercase().contains(&query)).map(|def| (path, module, def)));
        }
        found.sort_by_key(|(path, _, def)| (!def.name.to_lowercase().starts_with(&query), def.name.len(), &def.name, *path));
        let found = found.into_iter().take(MAX_SYMBOLS).map(|(path, module, def)| {
            json!({
                "name": def.name,
                "kind": symbol_kind(def.kind),
                "containerName": module,
                "location": self.location(path, def.span),
            })
        });
        Value::Array(found.collect())
    }

    // ── Documentation ──

    fn hover(&self, path: &Path, at: usize, _: &Value) -> Value {
        let markdown = |text: String| json!({"contents": {"kind": "markdown", "value": text}});
        if let Some(fields) = self.field_at(path, at) {
            let lines: Vec<String> = fields
                .iter()
                .take(6)
                .map(|(_, def, index)| {
                    let field = &def.fields[*index];
                    format!("```eseqlisp\n{}.{} {}\n```", def.name, field.name, field.detail)
                })
                .collect();
            return markdown(lines.join("\n"));
        }
        let Some((_, target)) = self.workspace.target_at(path, at) else { return Value::Null };
        match self.describe(path, &target) {
            Some((signature, doc)) if doc.is_empty() => markdown(format!("```eseqlisp\n{signature}\n```")),
            Some((signature, doc)) => markdown(format!("```eseqlisp\n{signature}\n```\n\n{doc}")),
            None => Value::Null,
        }
    }

    /// Signature and documentation.
    fn describe(&self, path: &Path, target: &Target) -> Option<(String, String)> {
        match target {
            Target::Local(index) => Some((self.workspace.files[path].locals[*index].name.clone(), "Local.".into())),
            Target::Def(found, _) => {
                let def = self.workspace.def(target)?;
                let mut doc = def.doc.clone().unwrap_or_default();
                if let Some((module, _)) = &self.workspace.files[found].module
                    && found != path
                {
                    doc.push_str(&format!("{}*{module}*", if doc.is_empty() { "" } else { "\n\n" }));
                }
                Some((def.signature.clone(), doc))
            }
            Target::Native(name) => {
                let native = self.workspace.natives.get(name)?;
                let signature = if native.signature.is_empty() { name.clone() } else { native.signature.clone() };
                let mut doc = native.doc.clone();
                if !native.keys.is_empty() {
                    doc.push_str(&format!("\n\nProps: {}", native.keys.join(" ")));
                }
                Some((signature, doc.trim().to_string()))
            }
            Target::Special(name) => {
                let (_, signature, doc) = SPECIAL_FORMS.iter().find(|(form, _, _)| form == name)?;
                Some((signature.to_string(), doc.to_string()))
            }
            _ => None,
        }
    }

    fn signature_help(&self, path: &Path, at: usize, _: &Value) -> Value {
        let file = &self.workspace.files[path];
        for call in file.enclosing(at).into_iter().rev() {
            let ExprKind::List(items) = &call.kind else { continue };
            let Some(head) = items.first().filter(|head| symbol(head).is_some() && span(head).1 < at) else { continue };
            let Some((_, r)) = file.ref_at(span(head).0) else { continue };
            let target = self.workspace.resolve(path, r);
            if matches!(target, Target::Local(_)) {
                return Value::Null;
            }
            let Some((signature, doc)) = self.describe(path, &target) else { return Value::Null };
            let mut info = json!({"label": signature, "documentation": {"kind": "markdown", "value": doc}});
            if let Some((parameters, active)) = parameters(&signature, items, at) {
                info["parameters"] = parameters;
                info["activeParameter"] = json!(active);
            }
            return json!({"signatures": [info], "activeSignature": 0});
        }
        Value::Null
    }

    // ── Completion ──

    fn completion(&self, path: &Path, at: usize, _: &Value) -> Value {
        let file = &self.workspace.files[path];
        let start = file.text[..at]
            .rfind(|ch: char| ch.is_whitespace() || "()|'\"`,;".contains(ch))
            .map_or(0, |found| found + file.text[found..].chars().next().map_or(1, char::len_utf8));
        let prefix = &file.text[start..at];
        if in_comment_or_string(&file.text, at) {
            return Value::Null;
        }
        let mut items = Completions { start: self.range(path, (start, at)), prefix, seen: HashSet::new(), out: Vec::new() };
        let enclosing = file.enclosing(at);
        let head_of = |list: &&Expr| children(list).first().and_then(|head| symbol(head)).map(str::to_string);

        // (import |) and (import m :refer (|)
        if let Some(import) = enclosing.iter().position(|list| head_of(list).as_deref() == Some("import")) {
            let list = children(enclosing[import]);
            if enclosing.len() > import + 1 {
                if let Some(module) = list.get(1).and_then(|module| symbol(module)) {
                    for (_, _, def) in self.workspace.exports(module) {
                        items.def(def, &def.name);
                    }
                }
            } else if prefix.starts_with(':') {
                [":as", ":refer"].iter().for_each(|key| items.add(key, 14, "", ""));
            } else {
                self.workspace.module_names().for_each(|module| items.add(module, 9, "module", ""));
            }
            return items.finish();
        }

        if prefix.starts_with(':') {
            let call = enclosing.iter().rev().find_map(|list| {
                let head = children(list).first().map(|head| span(head).0)?;
                file.ref_at(head).map(|(_, r)| self.workspace.resolve(path, r))
            });
            let keys = match &call {
                Some(Target::Native(name)) => self.workspace.natives.get(name).map(|native| native.keys.clone()),
                Some(target) => self.workspace.def(target).map(|def| {
                    let mut keys = def.keys.clone();
                    if def.kind == DefKind::Widget {
                        keys.extend(COMMON_PROPS.iter().map(|key| key.to_string()));
                    }
                    keys
                }),
                None => None,
            };
            keys.into_iter().flatten().for_each(|key| items.add(&key, 10, "", ""));
            return items.finish();
        }

        if let Some((owner, _)) = prefix.rsplit_once('.').filter(|(owner, _)| !owner.is_empty()) {
            let base = base_name(owner.trim_start_matches('#'));
            let local = file.locals_at(at).into_iter().find(|local| local.name == base);
            let owners = if base == owner || owner.starts_with('#') {
                self.workspace.fields_of(path, base, local)
            } else {
                self.workspace.fields_of(path, "", None)
            };
            // `eseq.mixer` is a module path, not an instance.
            if local.is_some() || self.workspace.def(&self.workspace.lookup(path, base)).is_some() {
                for (_, def, index) in owners {
                    let field = &def.fields[index];
                    items.add(&format!("{owner}.{}", field.name), 5, &def.name, &field.detail);
                }
                return items.finish();
            }
        }

        if let Some((namespace, _)) = prefix.split_once('/').filter(|(namespace, _)| !namespace.is_empty()) {
            let alias = file.imports.iter().find(|import| import.alias.as_deref() == Some(namespace));
            let module = alias.map_or(namespace, |import| import.module.as_str());
            for (_, _, def) in self.workspace.exports(module) {
                items.def(def, &format!("{namespace}/{}", def.name));
            }
        }

        file.locals_at(at).into_iter().for_each(|local| items.add(&local.name, 6, "local", ""));
        file.defs.iter().filter(|def| def.kind != DefKind::Possible).for_each(|def| items.def(def, &def.name));
        for import in &file.imports {
            if let Some(alias) = import.alias.as_ref().filter(|_| !prefix.contains('/')) {
                items.add(&format!("{alias}/"), 9, &import.module, "");
            }
            let exports = self.workspace.exports(&import.module);
            for (name, _) in &import.refers {
                if let Some((_, _, def)) = exports.iter().find(|(_, _, def)| def.name == *name) {
                    items.def(def, name);
                }
            }
        }
        SPECIAL_FORMS.iter().for_each(|(name, signature, doc)| items.add(name, 14, signature, doc));
        for def in self.workspace.shared_defs() {
            items.def(def, &def.name);
        }
        for (name, native) in self.workspace.natives.iter().filter(|(name, native)| !native.removed && !name.starts_with("__")) {
            items.add(name, if native.widget { 7 } else { 3 }, &native.signature, &native.doc);
        }
        // Only once a dotted name is being typed; there are hundreds.
        if prefix.contains('.') {
            self.workspace.module_names().for_each(|module| items.add(&format!("{module}/"), 9, "module", ""));
        }
        items.finish()
    }
}

struct Completions<'a> {
    start: Value,
    prefix: &'a str,
    seen: HashSet<String>,
    out: Vec<(bool, usize, Value)>,
}

impl Completions<'_> {
    fn def(&mut self, def: &Def, label: &str) {
        let kind = match def.kind {
            DefKind::Function | DefKind::Hook | DefKind::Possible => 3,
            DefKind::Macro => 14,
            DefKind::Widget | DefKind::Kind | DefKind::Process => 7,
            DefKind::Value | DefKind::State => 6,
        };
        self.add(label, kind, &def.signature, def.doc.as_deref().unwrap_or_default());
    }

    /// Nearer names are added first, and the first of a label wins.
    fn add(&mut self, label: &str, kind: u8, detail: &str, doc: &str) {
        let (lower, prefix) = (label.to_lowercase(), self.prefix.to_lowercase());
        if !lower.contains(&prefix) || !self.seen.insert(label.to_string()) {
            return;
        }
        let mut item = json!({
            "label": label,
            "kind": kind,
            "textEdit": {"range": self.start, "newText": label},
        });
        if !detail.is_empty() {
            item["detail"] = json!(detail);
        }
        if !doc.is_empty() {
            item["documentation"] = json!({"kind": "markdown", "value": doc});
        }
        self.out.push((!lower.starts_with(&prefix), self.out.len(), item));
    }

    fn finish(mut self) -> Value {
        self.out.sort_by_key(|(inner, order, _)| (*inner, *order));
        let incomplete = self.out.len() > MAX_COMPLETIONS;
        let items: Vec<Value> = self
            .out
            .into_iter()
            .take(MAX_COMPLETIONS)
            .enumerate()
            .map(|(rank, (_, _, mut item))| {
                item["sortText"] = json!(format!("{rank:04}"));
                item
            })
            .collect();
        json!({"isIncomplete": incomplete, "items": items})
    }
}

/// The parameters in `(name a &optional (b 1) &key c)` as label ranges, and
/// which one the cursor is on.
fn parameters(signature: &str, items: &[Expr], at: usize) -> Option<(Value, usize)> {
    let parsed = crate::syntax::parse(signature);
    let [Expr { kind: ExprKind::List(shape), .. }] = parsed.forms.as_slice() else { return None };
    let mut labels = Vec::new();
    let mut names = Vec::new();
    let (mut section, mut rest) = ("", None);
    for param in &shape[1..] {
        if let Some(marker) = symbol(param).filter(|name| name.starts_with('&')) {
            section = marker;
            continue;
        }
        if section == "&rest" {
            rest = Some(labels.len());
        }
        let (start, end) = span(param);
        let units = |to: usize| signature[..to].encode_utf16().count();
        labels.push(json!({"label": [units(start), units(end)]}));
        let name = symbol(param).or_else(|| children(param).first().and_then(|name| symbol(name)));
        names.push((section == "&key").then(|| name.unwrap_or_default().to_string()));
    }
    let before = items[1..].iter().filter(|item| span(item).1 < at).count();
    // On or just after `:key`, the parameter of that name.
    let keyword = items[1..].iter().take(before + 1).rev().take(2).find_map(|item| match &item.kind {
        ExprKind::Keyword(key) => names.iter().position(|name| name.as_deref() == Some(key)),
        _ => None,
    });
    let active = keyword.unwrap_or(before);
    let active = if active >= labels.len() { rest.unwrap_or(active) } else { active };
    (active < labels.len()).then_some((Value::Array(labels), active))
}

fn in_comment_or_string(text: &str, at: usize) -> bool {
    let (mut string, mut comment) = (false, false);
    let mut bytes = text.as_bytes()[..at].iter();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\n' if comment => comment = false,
            _ if comment => {}
            b'\\' if string => {
                bytes.next();
            }
            b'"' => string = !string,
            b';' if !string => comment = true,
            _ => {}
        }
    }
    string || comment
}

fn symbol_kind(kind: DefKind) -> u8 {
    match kind {
        DefKind::Function | DefKind::Macro | DefKind::Possible => 12,
        DefKind::Value | DefKind::State => 13,
        DefKind::Widget | DefKind::Kind | DefKind::Process => 5,
        DefKind::Hook => 24,
    }
}

fn publish(path: &Path, diagnostics: Vec<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": {"uri": path_to_uri(path), "diagnostics": diagnostics},
    })
}

fn range(lines: &LineIndex, text: &str, span: Span) -> Value {
    let position = |offset| {
        let (line, character) = lines.position(text, offset);
        json!({"line": line, "character": character})
    };
    json!({"start": position(span.0), "end": position(span.1)})
}

fn offset(lines: &LineIndex, text: &str, position: &Value) -> usize {
    let part = |name: &str| position[name].as_u64().unwrap_or_default() as usize;
    lines.offset(text, part("line"), part("character"))
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut at = 0;
    while at < encoded.len() {
        let hex = encoded.get(at + 1..at + 3).and_then(|hex| std::str::from_utf8(hex).ok());
        match (encoded[at], hex.and_then(|hex| u8::from_str_radix(hex, 16).ok())) {
            (b'%', Some(byte)) => {
                bytes.push(byte);
                at += 3;
            }
            (byte, _) => {
                bytes.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

pub fn path_to_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => uri.push(byte as char),
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}
