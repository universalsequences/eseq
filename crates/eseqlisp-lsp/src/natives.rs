//! Names the Rust side provides. The eseqlisp runtime documents its own;
//! the sequencer's are registered deep inside the app, so they are read from
//! its source, which also gives go-to-definition somewhere to go.

use crate::analysis::Span;
use eseqlisp::{Runtime, widgets::is_builtin_widget_name};
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct Native {
    pub signature: String,
    pub doc: String,
    pub keys: Vec<String>,
    pub widget: bool,
    /// Registered only to fail with this migration hint.
    pub removed: bool,
    pub source: Option<(PathBuf, Span)>,
}

/// Props every widget takes (GUIDE.md, "Widgets").
pub const COMMON_PROPS: &[&str] = &[":key", ":width", ":height", ":flex"];

pub fn load(repo: Option<&Path>) -> BTreeMap<String, Native> {
    let mut natives: BTreeMap<String, Native> = BTreeMap::new();
    let mut runtime = Runtime::new();
    let metadata = runtime.completion_metadata();
    for name in runtime.completion_symbols().iter().chain(metadata.keys()) {
        let meta = metadata.get(name);
        let widget = is_builtin_widget_name(name);
        let mut keys = meta.map(|meta| meta.keyword_args.clone()).unwrap_or_default();
        if widget {
            keys.extend(COMMON_PROPS.iter().filter(|key| !keys.iter().any(|k| k == *key)).map(|key| key.to_string()).collect::<Vec<_>>());
        }
        natives.insert(
            name.clone(),
            Native {
                signature: meta.map(|meta| meta.signature.clone()).unwrap_or_default(),
                doc: meta.map(|meta| meta.docs.clone()).unwrap_or_default(),
                keys,
                widget,
                ..Native::default()
            },
        );
    }
    if let Some(repo) = repo {
        let patterns = Patterns::new();
        for dir in ["crates/eseqlisp/src", "crates/sequencer/src"] {
            scan_dir(&repo.join(dir), &patterns, &mut natives);
        }
        scan_app_list(repo, &mut natives);
    }
    natives
}

struct Patterns {
    /// `register_native("name"` and its variants, with the signature and
    /// docs the `_with_docs` ones take next when they are literals.
    register: Regex,
    /// `("name", "(name args)", "docs")` in a documentation table, and
    /// `("name", "name was removed; …")` in a removal table.
    table: Regex,
    /// `const SOMETHING_NATIVE: &str = "name"`.
    constant: Regex,
    /// `(set! some-name …` in Lisp the host generates around panels, which
    /// is where the current instrument or effect is bound.
    generated: Regex,
}

impl Patterns {
    fn new() -> Self {
        let pattern = |text| Regex::new(text).expect("valid pattern");
        Self {
            register: pattern(
                r#"\b(register_(?:removed_|borrowing_|ref_aware_|vm_)?native[a-z_]*|document_symbol[a-z_]*|set_global_value)\(\s*"([^"\s]+)"(?:\s*,\s*"((?:[^"\\]|\\.)*)"(?:\s*,\s*"((?:[^"\\]|\\.)*)")?)?"#,
            ),
            table: pattern(r#"\(\s*"([^"\s]+)",\s*"((?:[^"\\]|\\(?s:.))*)"(?:,\s*"((?:[^"\\]|\\(?s:.))*)")?,?\s*\)"#),
            constant: pattern(r#"const [A-Z_]*(?:NATIVE|COMMAND)[A-Z_]*: &str = "([^"\s]+)""#),
            generated: pattern(r"\((?:set!|def|defstate) ([a-z]+(?:-[a-z]+)+) "),
        }
    }
}

fn scan_dir(dir: &Path, patterns: &Patterns, natives: &mut BTreeMap<String, Native>) {
    let mut files = Vec::new();
    rust_files(dir, &mut files);
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if !["register_", "document_symbol", "NATIVE", "REMOVED", "COMMAND", "set_global_value", "(set! "].iter().any(|word| text.contains(word)) {
            continue;
        }
        let code = &text[..text.rfind("#[cfg(test)]\nmod tests {").unwrap_or(text.len())];
        for found in patterns.register.captures_iter(code) {
            let name = found.get(2).expect("name group");
            let native = natives.entry(name.as_str().to_string()).or_default();
            if native.source.is_none() && !found[1].starts_with("document") {
                native.source = Some((path.clone(), (name.start(), name.end())));
            }
            let literal = |group| found.get(group).map(|text| unescape(text.as_str())).unwrap_or_default();
            if found[1].starts_with("register_removed") {
                native.removed = true;
                native.doc = literal(3);
            } else if found[1].contains("docs") || found[1].starts_with("document") {
                document(native, literal(3), literal(4));
            }
            if native.doc.is_empty() {
                native.doc = comment_above(code, found.get(0).expect("match").start());
            }
        }
        for found in patterns.table.captures_iter(code) {
            let (name, second) = (&found[1], unescape(&found[2]));
            if second.starts_with(&format!("{name} was removed")) {
                let native = natives.entry(name.to_string()).or_default();
                native.removed = true;
                native.doc = second;
            } else if second.strip_prefix('(').is_some_and(|rest| rest.starts_with(name)) {
                let docs = found.get(3).map(|docs| unescape(docs.as_str())).unwrap_or_default();
                document(natives.entry(name.to_string()).or_default(), second, docs);
            }
        }
        for found in patterns.constant.captures_iter(code).chain(patterns.generated.captures_iter(code)) {
            let name = found.get(1).expect("name group");
            natives
                .entry(name.as_str().to_string())
                .or_default()
                .source
                .get_or_insert_with(|| (path.clone(), (name.start(), name.end())));
        }
    }
}

/// Registered docs, which beat a comment near the registration.
fn document(native: &mut Native, signature: String, doc: String) {
    if native.signature.is_empty() {
        native.signature = signature;
        if !doc.is_empty() {
            native.doc = doc;
        }
    } else if native.doc.is_empty() {
        native.doc = doc;
    }
}

/// `APP_NATIVES`, the generated list of every native the app registers,
/// which covers the ones registered from loops and variables.
fn scan_app_list(repo: &Path, natives: &mut BTreeMap<String, Native>) {
    let text = std::fs::read_to_string(repo.join("crates/eseq-plugin/src/app_natives.rs")).unwrap_or_default();
    for line in text.lines() {
        if let Some(name) = line.trim().strip_prefix('"').and_then(|line| line.strip_suffix("\",")) {
            natives.entry(name.to_string()).or_default();
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains("tests") {
            continue;
        }
        if path.is_dir() {
            rust_files(&path, out);
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// The `//` block directly above the line holding `at`.
fn comment_above(text: &str, at: usize) -> String {
    let line_start = text[..at].rfind('\n').map_or(0, |at| at + 1);
    let mut lines: Vec<&str> = text[..line_start]
        .lines()
        .rev()
        .map(str::trim)
        .take_while(|line| line.starts_with("//"))
        .map(|line| line.trim_start_matches('/').trim())
        .collect();
    lines.reverse();
    lines.join("\n")
}

/// A Rust string literal's contents, line continuations included.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match (ch, ch == '\\') {
            (_, false) => out.push(ch),
            _ => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\n') => while chars.next_if(|ch| ch.is_whitespace()).is_some() {},
                Some(other) => out.push(other),
                None => {}
            },
        }
    }
    out
}
