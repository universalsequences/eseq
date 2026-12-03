use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::buffer::Buffer;
use crate::runtime::SymbolMetadata;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BufferMode {
    ESeqLisp,
    DGenLisp,
    /// Read-only C, as the DGenLisp compiler generates it: highlighting only.
    C,
    Named(String),
}

impl BufferMode {
    pub fn name(&self) -> &str {
        match self {
            BufferMode::ESeqLisp => "eseqlisp-mode",
            BufferMode::DGenLisp => "dgenlisp-mode",
            BufferMode::C => "c-mode",
            BufferMode::Named(name) => name,
        }
    }
}

impl Default for BufferMode {
    fn default() -> Self {
        Self::ESeqLisp
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenClass {
    Comment,
    String,
    Number,
    Keyword,
    Builtin,
    Special,
    Delimiter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSpan {
    pub start: usize,
    pub end: usize,
    pub class: TokenClass,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionMatch {
    pub start_col: usize,
    pub prefix: String,
    pub items: Vec<CompletionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub category: Option<String>,
    pub signature: Option<String>,
    pub docs: Option<String>,
}

const ESEQLISP_SPECIALS: &[(&str, &str, &str)] = &[
    ("def", "(def name value)", "Bind a global name."),
    ("fn", "(fn args...)", "Reference a function value."),
    (
        "lambda",
        "(lambda (args...) body...)",
        "Create an anonymous function.",
    ),
    ("if", "(if cond then else)", "Conditional expression."),
    (
        "let",
        "(let ((name value) ...) body...)",
        "Lexical bindings for body expressions.",
    ),
    (
        "do",
        "(do expr...)",
        "Evaluate expressions in sequence and return the last.",
    ),
    (
        "eval",
        "(eval source)",
        "Compile and run a Lisp source string.",
    ),
];

const ESEQLISP_BUILTINS: &[(&str, &str, &str)] = &[
    ("append", "(append list ...)", "Concatenate lists."),
    (
        "apply",
        "(apply fn arg ... xs)",
        "Call fn with the args followed by the items of xs.",
    ),
    (
        "clear-hooks",
        "(clear-hooks)",
        "Remove all registered sequencer hook callbacks.",
    ),
    ("cons", "(cons value list)", "Prepend a value to a list."),
    (
        "compile-current",
        "(compile-current)",
        "Ask the host to compile the current buffer.",
    ),
    (
        "dict",
        "(dict :key value ...)",
        "Create a map from keyword/value pairs.",
    ),
    ("empty?", "(empty? xs)", "Return true when a list is empty."),
    (
        "eval-buffer-command",
        "(eval-buffer-command)",
        "Evaluate the entire current buffer.",
    ),
    (
        "eval-current-buffer",
        "(eval-current-buffer)",
        "Evaluate the current buffer through the editor reload pipeline.",
    ),
    (
        "eval-sexp",
        "(eval-sexp)",
        "Evaluate the s-expression at the cursor.",
    ),
    (
        "find-by-key",
        "(find-by-key list :key value)",
        "First map in list whose :key field equals value, or nil.",
    ),
    (
        "filter",
        "(filter fn xs)",
        "Return a list of items where fn returns truthy.",
    ),
    ("first", "(first list)", "Return the first item in a list."),
    (
        "for-each",
        "(for-each fn xs)",
        "Call fn for each item in a list, for side effects.",
    ),
    ("get", "(get map :key)", "Lookup a keyword in a map."),
    ("keys", "(keys map)", "Return map keys as keywords."),
    ("len", "(len value)", "Length of a list or string."),
    ("list", "(list item ...)", "Create a list."),
    (
        "map",
        "(map fn xs)",
        "Return a list produced by applying fn to each item.",
    ),
    (
        "max",
        "(max a b ...)",
        "Return the largest numeric argument.",
    ),
    (
        "merge",
        "(merge map :key value ...)",
        "Return a new map with overrides.",
    ),
    (
        "min",
        "(min a b ...)",
        "Return the smallest numeric argument.",
    ),
    ("not", "(not value)", "Logical negation."),
    (
        "nth",
        "(nth list idx)",
        "Return the 0-based item from a list.",
    ),
    (
        "rand-int",
        "(rand-int end) or (rand-int start end)",
        "Pseudo-random integer.",
    ),
    (
        "range",
        "(range end) or (range start end)",
        "Build a numeric range list.",
    ),
    (
        "reduce",
        "(reduce fn acc xs)",
        "Fold a list left-to-right, carrying an accumulator.",
    ),
    (
        "rest",
        "(rest list)",
        "Return a list without its first item.",
    ),
    ("reverse", "(reverse list)", "Reverse a list."),
    (
        "save-current-buffer",
        "(save-current-buffer)",
        "Save the current buffer through the editor.",
    ),
    (
        "source",
        "(source value ...)",
        "Render evaluable Lisp source.",
    ),
    ("str", "(str value ...)", "Render values to a string."),
    (
        "zip",
        "(zip xs ys ...)",
        "Combine lists positionally, stopping at the shortest input.",
    ),
];

/// Tokens highlighted as special forms in DGenLisp buffers.
///
/// Signatures and docs for these names come from the generated manifest (see
/// [`dgenlisp_manifest_items`]), so this list decides syntax emphasis only and
/// deliberately carries names alone — a second doc catalog is exactly what the
/// manifest exists to prevent.
const DGENLISP_HIGHLIGHT_SPECIALS: &[&str] = &[
    "def",
    "defmacro",
    "param",
    "in",
    "out",
    "make-history",
    "read-history",
    "write-history",
];

pub fn completion_match(
    mode: &BufferMode,
    buffer: &Buffer,
    runtime_symbols: &[String],
    runtime_metadata: &HashMap<String, SymbolMetadata>,
    module_names: &[String],
) -> Option<CompletionMatch> {
    completion_match_with_extras(mode, buffer, runtime_symbols, runtime_metadata, module_names, &[])
}

/// [`completion_match`] with extra symbol candidates (a mode's own names,
/// `mode-add-completions`), offered wherever runtime symbols are.
pub fn completion_match_with_extras(
    mode: &BufferMode,
    buffer: &Buffer,
    runtime_symbols: &[String],
    runtime_metadata: &HashMap<String, SymbolMetadata>,
    module_names: &[String],
    extras: &[CompletionItem],
) -> Option<CompletionMatch> {
    let line = buffer.lines.get(buffer.cursor.0)?;
    let cursor_col = buffer.cursor.1.min(line.len());
    let (start_col, prefix) = symbol_prefix(line, cursor_col).or_else(|| {
        import_module_position(buffer, cursor_col).then(|| (cursor_col, String::new()))
    })?;
    let prefix_lower = prefix.to_ascii_lowercase();
    let mut seen = HashSet::new();
    let candidates = if import_module_position(buffer, start_col) {
        module_names
            .iter()
            .map(|label| CompletionItem {
                label: label.clone(),
                category: Some("module".to_string()),
                signature: Some(format!("(import {label})")),
                docs: Some("Installed package or importable module.".to_string()),
            })
            .collect()
    } else if prefix.starts_with(':') {
        contextual_keyword_candidates(buffer, start_col, runtime_metadata)?
    } else {
        // Extras first, so their docs win the label de-duplication below.
        let mut candidates = extras.to_vec();
        candidates.extend(completion_candidates(mode, runtime_symbols, buffer));
        candidates
    };
    let mut items = candidates
        .into_iter()
        .filter(|item| {
            let label_lower = item.label.to_ascii_lowercase();
            label_lower.starts_with(&prefix_lower)
        })
        .filter(|item| seen.insert(item.label.clone()))
        .collect::<Vec<_>>();
    for item in &mut items {
        if item.signature.is_none() || item.docs.is_none() {
            if let Some(meta) = runtime_metadata.get(&item.label) {
                item.signature.get_or_insert_with(|| meta.signature.clone());
                item.docs.get_or_insert_with(|| meta.docs.clone());
            }
        }
    }
    items.sort_by(|a, b| a.label.cmp(&b.label));
    if items.is_empty() {
        return None;
    }
    Some(CompletionMatch {
        start_col,
        prefix,
        items,
    })
}

pub fn has_completion_prefix(buffer: &Buffer) -> bool {
    let Some(line) = buffer.lines.get(buffer.cursor.0) else {
        return false;
    };
    let cursor_col = buffer.cursor.1.min(line.len());
    symbol_prefix(line, cursor_col).is_some() || has_import_module_prefix(buffer)
}

pub fn has_import_module_prefix(buffer: &Buffer) -> bool {
    let Some(line) = buffer.lines.get(buffer.cursor.0) else {
        return false;
    };
    let cursor_col = buffer.cursor.1.min(line.len());
    let start_col = symbol_prefix(line, cursor_col)
        .map(|(start_col, _)| start_col)
        .unwrap_or(cursor_col);
    import_module_position(buffer, start_col)
}

pub fn highlight_line(
    mode: &BufferMode,
    line: &str,
    runtime_symbols: &[String],
    buffer: &Buffer,
) -> Vec<TokenSpan> {
    let known = completion_labels(mode, runtime_symbols, buffer);
    highlight_line_with_known(mode, line, &known)
}

pub fn highlight_lines<'a>(
    mode: &BufferMode,
    lines: impl IntoIterator<Item = &'a String>,
    runtime_symbols: &[String],
    buffer: &Buffer,
) -> Vec<Vec<TokenSpan>> {
    let known = completion_labels(mode, runtime_symbols, buffer);
    lines
        .into_iter()
        .map(|line| highlight_line_with_known(mode, line, &known))
        .collect()
}

/// Symbol membership lives longer than a highlighted viewport. Scrolling
/// tokenizes new lines without rescanning definitions or copying completions.
#[derive(Debug)]
pub struct HighlightVocabulary {
    mode: BufferMode,
    known: HashSet<Cow<'static, str>>,
}

impl HighlightVocabulary {
    pub fn new(buffer: &Buffer, runtime_symbols: &[String]) -> Self {
        Self {
            mode: buffer.mode.clone(),
            known: completion_labels(&buffer.mode, runtime_symbols, buffer)
                .into_iter().map(|label| Cow::Owned(label.into_owned())).collect(),
        }
    }

    pub fn highlight_lines<'a>(&self, lines: impl IntoIterator<Item = &'a String>) -> Vec<Vec<TokenSpan>> {
        lines.into_iter().map(|line| highlight_line_with_known(&self.mode, line, &self.known)).collect()
    }
}

fn highlight_line_with_known(
    mode: &BufferMode,
    line: &str,
    known: &HashSet<Cow<'_, str>>,
) -> Vec<TokenSpan> {
    if *mode == BufferMode::C {
        return highlight_c_line(line);
    }
    // TokenSpan coordinates are character columns, not UTF-8 byte offsets.
    // Keep byte boundaries only for extracting token text.
    let chars = line.char_indices().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let mut idx = 0usize;

    while idx < chars.len() {
        let ch = chars[idx].1;
        match ch {
            // `#'sym` is a reactive-binding quote, not a comment.
            ';' | '#' if !(ch == '#' && chars.get(idx + 1).is_some_and(|(_, c)| *c == '\'')) => {
                spans.push(TokenSpan {
                    start: idx,
                    end: chars.len(),
                    class: TokenClass::Comment,
                });
                break;
            }
            '"' => {
                let start = idx;
                idx += 1;
                while idx < chars.len() {
                    let ch = chars[idx].1;
                    idx += 1;
                    if ch == '\\' {
                        // An escape: the next character is content.
                        idx = (idx + 1).min(chars.len());
                    } else if ch == '"' {
                        break;
                    }
                }
                spans.push(TokenSpan {
                    start,
                    end: idx,
                    class: TokenClass::String,
                });
            }
            '(' | ')' | '[' | ']' | '{' | '}' => {
                spans.push(TokenSpan {
                    start: idx,
                    end: idx + 1,
                    class: TokenClass::Delimiter,
                });
                idx += 1;
            }
            _ if ch.is_whitespace() => {
                idx += 1;
            }
            _ => {
                let start = idx;
                let start_byte = chars[idx].0;
                idx += 1;
                while idx < chars.len() && is_symbol_char(chars[idx].1) {
                    idx += 1;
                }
                let end_byte = chars.get(idx).map(|(byte, _)| *byte).unwrap_or(line.len());
                let token = &line[start_byte..end_byte];
                let class = classify_token(mode, token, &known);
                if let Some(class) = class {
                    spans.push(TokenSpan {
                        start,
                        end: idx,
                        class,
                    });
                }
            }
        }
    }

    spans
}

const C_KEYWORDS: &[&str] = &[
    "break", "case", "continue", "default", "do", "else", "for", "goto", "if", "return", "sizeof",
    "switch", "typedef", "while",
];

const C_TYPES: &[&str] = &[
    "auto", "bool", "char", "const", "double", "enum", "extern", "float", "inline", "int", "long",
    "register", "restrict", "short", "signed", "static", "struct", "union", "unsigned", "void",
    "volatile",
];

/// C is tokenized a line at a time like the Lisps, so a block comment is
/// coloured only on the line that opens it. Generated C keeps them on one line.
fn highlight_c_line(line: &str) -> Vec<TokenSpan> {
    let chars = line.chars().collect::<Vec<_>>();
    let mut spans = Vec::new();
    let mut push = |start: usize, end: usize, class: TokenClass| spans.push(TokenSpan { start, end, class });
    let mut idx = 0usize;
    let first = chars.iter().position(|ch| !ch.is_whitespace());
    // A preprocessor line: the directive is the keyword, an `<header>` a string.
    let directive = first.is_some_and(|at| chars[at] == '#');
    if let (true, Some(at)) = (directive, first) {
        idx = at + 1;
        while idx < chars.len() && (chars[idx].is_alphanumeric() || chars[idx] == '_') {
            idx += 1;
        }
        push(at, idx, TokenClass::Special);
    }

    while idx < chars.len() {
        let ch = chars[idx];
        let next = chars.get(idx + 1).copied();
        match ch {
            '/' if next == Some('/') => {
                push(idx, chars.len(), TokenClass::Comment);
                break;
            }
            '/' if next == Some('*') => {
                let start = idx;
                idx += 2;
                while idx < chars.len() && !(chars[idx] == '/' && chars[idx - 1] == '*' && idx > start + 2) {
                    idx += 1;
                }
                idx = (idx + 1).min(chars.len());
                push(start, idx, TokenClass::Comment);
            }
            '"' | '\'' => {
                let start = idx;
                idx += 1;
                while idx < chars.len() {
                    let inner = chars[idx];
                    idx += 1;
                    if inner == '\\' {
                        idx = (idx + 1).min(chars.len());
                    } else if inner == ch {
                        break;
                    }
                }
                push(start, idx, TokenClass::String);
            }
            '<' if directive => {
                let start = idx;
                while idx < chars.len() && chars[idx] != '>' {
                    idx += 1;
                }
                idx = (idx + 1).min(chars.len());
                push(start, idx, TokenClass::String);
            }
            '(' | ')' | '[' | ']' | '{' | '}' => {
                push(idx, idx + 1, TokenClass::Delimiter);
                idx += 1;
            }
            _ if ch.is_ascii_digit() || (ch == '.' && next.is_some_and(|c| c.is_ascii_digit())) => {
                let start = idx;
                idx += 1;
                while idx < chars.len() {
                    let digit = chars[idx];
                    // An exponent's sign belongs to the number: 1.0e-5f.
                    let hex = chars[start..idx].iter().any(|c| matches!(c, 'x' | 'X'));
                    let exponent_sign = matches!(digit, '+' | '-')
                        && matches!((hex, chars[idx - 1]), (false, 'e' | 'E') | (true, 'p' | 'P'));
                    if digit.is_ascii_alphanumeric() || digit == '.' || exponent_sign {
                        idx += 1;
                    } else {
                        break;
                    }
                }
                push(start, idx, TokenClass::Number);
            }
            _ if ch.is_alphabetic() || ch == '_' => {
                let start = idx;
                while idx < chars.len() && (chars[idx].is_alphanumeric() || chars[idx] == '_') {
                    idx += 1;
                }
                let word = chars[start..idx].iter().collect::<String>();
                let called = chars[idx..].iter().find(|c| !c.is_whitespace()) == Some(&'(');
                if C_KEYWORDS.contains(&word.as_str()) {
                    push(start, idx, TokenClass::Special);
                } else if C_TYPES.contains(&word.as_str()) || word.ends_with("_t") {
                    push(start, idx, TokenClass::Keyword);
                } else if called {
                    push(start, idx, TokenClass::Builtin);
                }
            }
            _ => idx += 1,
        }
    }

    spans
}

fn classify_token(
    mode: &BufferMode,
    token: &str,
    known: &HashSet<Cow<'_, str>>,
) -> Option<TokenClass> {
    if token.is_empty() {
        return None;
    }
    if token.starts_with(':') || token.starts_with('@') {
        return Some(TokenClass::Keyword);
    }
    if token.parse::<f64>().is_ok() || crate::parser::parse_radix_integer_literal(token).is_some() {
        return Some(TokenClass::Number);
    }
    if is_special_form(mode, token) {
        return Some(TokenClass::Special);
    }
    if known.contains(token) {
        return Some(TokenClass::Builtin);
    }
    None
}

fn import_module_position(buffer: &Buffer, prefix_start_col: usize) -> bool {
    enclosing_form_tokens_before_cursor(buffer, prefix_start_col)
        .is_some_and(|tokens| tokens.len() == 1 && tokens[0] == "import")
}

fn contextual_keyword_candidates(
    buffer: &Buffer,
    prefix_start_col: usize,
    runtime_metadata: &HashMap<String, SymbolMetadata>,
) -> Option<Vec<CompletionItem>> {
    let (callee, expects_keyword) = enclosing_form_context(buffer, prefix_start_col)?;
    if !expects_keyword {
        return None;
    }
    let metadata = runtime_metadata.get(&callee)?;
    let mut seen = HashSet::new();
    let items = metadata
        .keyword_args
        .iter()
        .filter(|keyword| seen.insert((*keyword).clone()))
        .map(|keyword| CompletionItem {
            label: keyword.clone(),
            category: Some(format!("{callee} keyword")),
            signature: Some(metadata.signature.clone()),
            docs: Some(format!("Keyword argument for {callee}.\n{}", metadata.docs)),
        })
        .collect::<Vec<_>>();
    (!items.is_empty()).then_some(items)
}

/// Return the innermost open form's callee and whether the cursor is at a
/// keyword-name position. The scanner deliberately considers only top-level
/// arguments in that form, so nested callback/list expressions do not disturb
/// keyword/value pairing.
fn enclosing_form_context(buffer: &Buffer, prefix_start_col: usize) -> Option<(String, bool)> {
    let tokens = enclosing_form_tokens_before_cursor(buffer, prefix_start_col)?;
    let callee = tokens.first()?.clone();

    let mut expects_keyword = true;
    for token in tokens.iter().skip(1) {
        if expects_keyword && token.starts_with(':') {
            expects_keyword = false;
        } else if !expects_keyword {
            expects_keyword = true;
        }
    }
    Some((callee, expects_keyword))
}

fn enclosing_form_tokens_before_cursor(
    buffer: &Buffer,
    prefix_start_col: usize,
) -> Option<Vec<String>> {
    let mut source = String::new();
    for (row, line) in buffer.lines.iter().enumerate().take(buffer.cursor.0 + 1) {
        if row == buffer.cursor.0 {
            source.push_str(&line[..prefix_start_col.min(line.len())]);
        } else {
            source.push_str(line);
            source.push('\n');
        }
    }

    let bytes = source.as_bytes();
    let mut stack = Vec::new();
    let mut in_string = false;
    let mut escaped = false;
    let mut in_comment = false;
    for (index, byte) in bytes.iter().copied().enumerate() {
        if in_comment {
            if byte == b'\n' {
                in_comment = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b';' => in_comment = true,
            b'#' if bytes.get(index + 1) != Some(&b'\'') => in_comment = true,
            b'"' => in_string = true,
            b'(' => stack.push(index),
            b')' => {
                stack.pop();
            }
            _ => {}
        }
    }
    let open = *stack.last()?;
    Some(top_level_form_tokens(&source[open + 1..]))
}

fn top_level_form_tokens(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut token_start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut in_comment = false;
    let finish_token = |end: usize, token_start: &mut Option<usize>, tokens: &mut Vec<String>| {
        if let Some(start) = token_start.take() {
            tokens.push(source[start..end].to_string());
        }
    };

    for (index, byte) in bytes.iter().copied().enumerate() {
        if in_comment {
            if byte == b'\n' {
                in_comment = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
                if depth == 0 {
                    finish_token(index + 1, &mut token_start, &mut tokens);
                }
            }
            continue;
        }
        match byte {
            b';' | b'#' if depth == 0 && !(byte == b'#' && bytes.get(index + 1) == Some(&b'\'')) => {
                finish_token(index, &mut token_start, &mut tokens);
                in_comment = true;
            }
            b'"' => {
                if depth == 0 && token_start.is_none() {
                    token_start = Some(index);
                }
                in_string = true;
            }
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    finish_token(index, &mut token_start, &mut tokens);
                    token_start = Some(index);
                }
                depth += 1;
            }
            b')' | b']' | b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    finish_token(index + 1, &mut token_start, &mut tokens);
                }
            }
            byte if depth == 0 && (byte as char).is_whitespace() => {
                finish_token(index, &mut token_start, &mut tokens);
            }
            _ if depth == 0 && token_start.is_none() => token_start = Some(index),
            _ => {}
        }
    }
    finish_token(source.len(), &mut token_start, &mut tokens);
    tokens
}

fn completion_candidates(
    mode: &BufferMode,
    runtime_symbols: &[String],
    buffer: &Buffer,
) -> Vec<CompletionItem> {
    let mut items = match mode {
        BufferMode::ESeqLisp | BufferMode::Named(_) => {
            static_items(ESEQLISP_SPECIALS, Some("special form"))
        }
        BufferMode::DGenLisp => Vec::new(),
        // C is read-only: nothing to complete, and no Lisp definitions to scan.
        BufferMode::C => return Vec::new(),
    };
    items.extend(buffer_defined_symbols(buffer));
    match mode {
        BufferMode::ESeqLisp | BufferMode::Named(_) => {
            items.extend(static_items(ESEQLISP_BUILTINS, Some("builtin")));
            items.extend(runtime_symbols.iter().cloned().map(|label| CompletionItem {
                label,
                category: None,
                signature: None,
                docs: None,
            }));
        }
        BufferMode::DGenLisp => items.extend(dgenlisp_manifest_items().iter().cloned()),
        BufferMode::C => {}
    }
    items
}

/// Label-only view of [`completion_candidates`] for syntax highlighting.
///
/// Highlighting runs over the visible lines on every frame and only ever asks
/// whether a token is a known name, so it must not clone the signatures and
/// docs that ride along on a [`CompletionItem`] — the DGenLisp manifest alone
/// is ~200 entries with multi-line docs. Static and manifest labels are
/// borrowed; only buffer-local definitions allocate.
fn completion_labels<'a>(
    mode: &BufferMode,
    runtime_symbols: &'a [String],
    buffer: &Buffer,
) -> HashSet<Cow<'a, str>> {
    let mut labels = HashSet::new();
    if *mode == BufferMode::C {
        return labels;
    }
    labels.extend(
        buffer_defined_symbols(buffer)
            .into_iter()
            .map(|item| Cow::Owned(item.label)),
    );
    match mode {
        BufferMode::ESeqLisp | BufferMode::Named(_) => {
            labels.extend(
                ESEQLISP_SPECIALS
                    .iter()
                    .chain(ESEQLISP_BUILTINS)
                    .map(|(label, _, _)| Cow::Borrowed(*label)),
            );
            labels.extend(runtime_symbols.iter().map(|label| Cow::Borrowed(&**label)));
        }
        BufferMode::DGenLisp => labels.extend(
            dgenlisp_manifest_labels()
                .iter()
                .map(|label| Cow::Borrowed(&**label)),
        ),
        BufferMode::C => {}
    }
    labels
}

fn dgenlisp_manifest_labels() -> &'static HashSet<String> {
    static LABELS: OnceLock<HashSet<String>> = OnceLock::new();
    LABELS.get_or_init(|| {
        dgenlisp_manifest_items()
            .iter()
            .map(|item| item.label.clone())
            .collect()
    })
}

fn dgenlisp_manifest_items() -> &'static [CompletionItem] {
    static ITEMS: OnceLock<Vec<CompletionItem>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        let manifest = crate::dgenlisp::manifest();
        let mut items = Vec::new();
        for (key, fallback_category) in [
            ("operators", "operator"),
            ("special_forms", "special form"),
            ("constants", "constant"),
            ("attributes", "attribute"),
        ] {
            let entries = manifest
                .get(key)
                .and_then(serde_json::Value::as_array)
                .unwrap_or_else(|| panic!("bundled dgenlisp-operators.json must contain {key}"));
            for entry in entries {
                let Some(name) = entry.get("name").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let category = entry
                    .get("category")
                    .and_then(serde_json::Value::as_str)
                    .filter(|category| !matches!(*category, "uncategorized" | "internal"))
                    .map(|category| match category {
                        "preamble" => "macro".to_string(),
                        other => other.replace('_', " "),
                    })
                    .unwrap_or_else(|| fallback_category.to_string());
                let signatures = entry
                    .get("signatures")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                let mut docs = entry
                    .get("summary")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .into_iter()
                    .collect::<Vec<_>>();
                docs.extend(signatures.iter().skip(1).cloned());
                if let Some(inputs) = manifest_port_summary(entry, "inputs") {
                    docs.push(format!("inlets: {inputs}"));
                }
                if let Some(outputs) = manifest_port_summary(entry, "outputs") {
                    docs.push(format!("outlets: {outputs}"));
                }
                let item = CompletionItem {
                    label: name.to_string(),
                    category: Some(category),
                    signature: signatures.first().cloned(),
                    docs: (!docs.is_empty()).then(|| docs.join("\n")),
                };
                items.push(item.clone());
                if let Some(aliases) = entry.get("aliases").and_then(serde_json::Value::as_array) {
                    for alias in aliases.iter().filter_map(serde_json::Value::as_str) {
                        let mut alias_item = item.clone();
                        alias_item.label = alias.to_string();
                        items.push(alias_item);
                    }
                }
            }
        }
        items
    })
}

fn manifest_port_summary(entry: &serde_json::Value, key: &str) -> Option<String> {
    let ports = entry.get(key)?.as_array()?;
    if ports.is_empty() {
        return None;
    }
    Some(
        ports
            .iter()
            .map(|port| {
                let name = port
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("value");
                let kind = port.get("kind").and_then(serde_json::Value::as_str);
                match kind {
                    Some(kind) => format!("{name}: {kind}"),
                    None => name.to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn buffer_defined_symbols(buffer: &Buffer) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for line in &buffer.lines {
        let trimmed = line.trim_start();
        if !trimmed.starts_with("(def ") && !trimmed.starts_with("(defmacro ") {
            continue;
        }
        let rest = if let Some(rest) = trimmed.strip_prefix("(defmacro ") {
            rest
        } else {
            trimmed.strip_prefix("(def ").unwrap_or("")
        };
        if let Some(name) = rest.split_whitespace().next() {
            let name = name.trim_matches(|ch: char| ch == '(' || ch == ')');
            if !name.is_empty() {
                items.push(CompletionItem {
                    label: name.to_string(),
                    category: Some("local".to_string()),
                    signature: Some(format!("({name} ...)")),
                    docs: Some("User-defined symbol from the current buffer.".to_string()),
                });
            }
        }
    }
    items
}

fn is_special_form(mode: &BufferMode, token: &str) -> bool {
    match mode {
        BufferMode::ESeqLisp | BufferMode::Named(_) => ESEQLISP_SPECIALS
            .iter()
            .any(|(label, _, _)| *label == token),
        BufferMode::DGenLisp => DGENLISP_HIGHLIGHT_SPECIALS.contains(&token),
        BufferMode::C => C_KEYWORDS.contains(&token),
    }
}

fn static_items(entries: &[(&str, &str, &str)], category: Option<&str>) -> Vec<CompletionItem> {
    entries
        .iter()
        .map(|(label, signature, docs)| CompletionItem {
            label: (*label).to_string(),
            category: category.map(str::to_string),
            signature: Some((*signature).to_string()),
            docs: Some((*docs).to_string()),
        })
        .collect()
}

fn symbol_prefix(line: &str, cursor_col: usize) -> Option<(usize, String)> {
    if cursor_col == 0 {
        return None;
    }
    let chars = line.chars().collect::<Vec<_>>();
    let end = cursor_col.min(chars.len());
    let mut start = end;
    while start > 0 && is_symbol_char(chars[start - 1]) {
        start -= 1;
    }
    if start == end {
        return None;
    }
    let prefix = chars[start..end].iter().collect::<String>().to_lowercase();
    if prefix.is_empty() {
        return None;
    }
    Some((start, prefix))
}

fn is_symbol_char(ch: char) -> bool {
    !ch.is_whitespace()
        && !matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | ';' | '#'
        )
}

#[cfg(test)]
mod tests {
    use super::{
        BufferMode, TokenClass, completion_candidates, completion_labels, completion_match,
        highlight_line, highlight_lines, symbol_prefix,
    };
    use crate::buffer::Buffer;
    use crate::runtime::SymbolMetadata;
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn escaped_quote_stays_inside_the_string_token() {
        let line = r#"(f "a\"b" x)"#;
        let buffer = Buffer::from_text(0, "*test*", line);
        let spans = highlight_line(&BufferMode::ESeqLisp, line, &[], &buffer);
        let string = spans.iter().find(|span| span.class == TokenClass::String).expect("string span");
        assert_eq!((string.start, string.end), (3, 9));
    }

    #[test]
    fn hex_and_binary_literals_highlight_as_numbers() {
        let line = "(bit-xor 0xACE1 0b1011 -0x10 0xZZ)";
        let buffer = Buffer::from_text(0, "*test*", line);
        let spans = highlight_line(&BufferMode::ESeqLisp, line, &[], &buffer);
        let class_of = |text: &str| {
            let start = line.find(text).unwrap();
            spans.iter().find(|span| span.start == start).map(|span| span.class)
        };
        assert_eq!(class_of("0xACE1"), Some(TokenClass::Number));
        assert_eq!(class_of("0b1011"), Some(TokenClass::Number));
        assert_eq!(class_of("-0x10"), Some(TokenClass::Number));
        assert_ne!(class_of("0xZZ"), Some(TokenClass::Number));
    }

    #[test]
    fn hash_quote_binding_is_not_a_comment() {
        let line = "(pill-label \"WAV\" #'master.recording :font 11) ; tail";
        let buffer = Buffer::from_text(0, "*test*", line);
        let spans = highlight_line(&BufferMode::ESeqLisp, line, &[], &buffer);
        let class_at = |text: &str| {
            let start = line.find(text).unwrap();
            spans.iter().find(|span| span.start == start).map(|span| span.class)
        };
        assert_eq!(class_at(":font"), Some(TokenClass::Keyword));
        assert_eq!(class_at("11"), Some(TokenClass::Number));
        assert_eq!(class_at("; tail"), Some(TokenClass::Comment));
        let comments = spans.iter().filter(|span| span.class == TokenClass::Comment).count();
        assert_eq!(comments, 1);
    }

    #[test]
    fn eseqlisp_completion_uses_runtime_symbols() {
        let mut buffer = Buffer::from_text(0, "*test*", "(seq-");
        buffer.cursor = (0, 5);
        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &[String::from("seq-step"), String::from("seq-track-steps")],
            &HashMap::new(),
            &[],
        )
        .unwrap();
        assert_eq!(result.start_col, 1);
        assert!(result.items.iter().any(|item| item.label == "seq-step"));
    }

    #[test]
    fn import_completion_uses_dotted_module_prefix_in_first_argument() {
        let mut buffer = Buffer::from_text(0, "*test*", "(import alez.j");
        buffer.cursor = (0, buffer.lines[0].len());
        let modules = vec![
            "alez.jaki".to_string(),
            "alez.jaki.core".to_string(),
            "alez.jaki.surface".to_string(),
            "eseq.mixer".to_string(),
        ];

        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &["runtime-symbol".to_string()],
            &HashMap::new(),
            &modules,
        )
        .expect("import module completion");
        let labels = result.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>();

        assert_eq!(result.start_col, "(import ".len());
        assert_eq!(result.prefix, "alez.j");
        assert_eq!(
            labels,
            vec!["alez.jaki", "alez.jaki.core", "alez.jaki.surface"]
        );
    }

    #[test]
    fn import_completion_supports_an_empty_first_argument() {
        let mut buffer = Buffer::from_text(0, "*test*", "(import ");
        buffer.cursor = (0, buffer.lines[0].len());

        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &[],
            &HashMap::new(),
            &["alez.jaki".to_string(), "eseq.mixer".to_string()],
        )
        .expect("empty import completion");

        assert_eq!(result.start_col, buffer.cursor.1);
        assert_eq!(result.prefix, "");
        assert_eq!(result.items.len(), 2);
        assert!(super::has_completion_prefix(&buffer));
    }

    #[test]
    fn import_modules_are_not_offered_after_the_first_argument() {
        let mut buffer = Buffer::from_text(0, "*test*", "(import foo :refer (al");
        buffer.cursor = (0, buffer.lines[0].len());

        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &["alpha-runtime".to_string()],
            &HashMap::new(),
            &["alez.jaki.core".to_string()],
        )
        .expect("ordinary symbol completion inside refer list");

        assert!(result.items.iter().any(|item| item.label == "alpha-runtime"));
        assert!(!result.items.iter().any(|item| item.label == "alez.jaki.core"));
    }

    #[test]
    fn completion_suggests_contextual_keywords_from_callee_metadata() {
        let mut buffer = Buffer::from_text(0, "*test*", "(box :backg");
        buffer.cursor = (0, buffer.lines[0].len());
        let metadata = HashMap::from([(
            "box".to_string(),
            SymbolMetadata {
                signature: "(box :background color :border-color color :padding cells child ...)"
                    .to_string(),
                docs: "Layout container.".to_string(),
                keyword_args: vec![
                    ":background".to_string(),
                    ":border-color".to_string(),
                    ":padding".to_string(),
                ],
            },
        )]);

        let result =
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &metadata, &[]).unwrap();

        assert_eq!(result.start_col, 5);
        assert_eq!(
            result.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>(),
            vec![":background"]
        );
    }

    #[test]
    fn bare_colon_lists_all_contextual_keywords() {
        let mut buffer = Buffer::from_text(0, "*test*", "(def-sequencer \"pulse\" :");
        buffer.cursor = (0, buffer.lines[0].len());
        let metadata = HashMap::from([(
            "def-sequencer".to_string(),
            SymbolMetadata {
                signature: "(def-sequencer name :resolution value :tick callback :init callback)"
                    .to_string(),
                docs: "Define a sequencer.".to_string(),
                keyword_args: vec![
                    ":resolution".to_string(),
                    ":tick".to_string(),
                    ":init".to_string(),
                ],
            },
        )]);

        let result =
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &metadata, &[]).unwrap();
        let labels = result.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>();

        assert_eq!(labels, vec![":init", ":resolution", ":tick"]);
    }

    #[test]
    fn keyword_valued_signature_examples_are_not_treated_as_argument_names() {
        let mut buffer = Buffer::from_text(0, "*test*", "(seq-emit :");
        buffer.cursor = (0, buffer.lines[0].len());
        let metadata = HashMap::from([(
            "seq-emit".to_string(),
            SymbolMetadata {
                signature: "(seq-emit :track track :at :now)".to_string(),
                docs: "Emit an event.".to_string(),
                keyword_args: vec![":track".to_string(), ":at".to_string()],
            },
        )]);

        let result =
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &metadata, &[]).unwrap();
        let labels = result.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>();

        assert_eq!(labels, vec![":at", ":track"]);
    }

    #[test]
    fn contextual_keywords_are_not_offered_in_a_keyword_value_position() {
        let mut buffer = Buffer::from_text(0, "*test*", "(box :background :");
        buffer.cursor = (0, buffer.lines[0].len());
        let metadata = HashMap::from([(
            "box".to_string(),
            SymbolMetadata {
                signature: "(box :background color :padding cells child ...)".to_string(),
                docs: "Layout container.".to_string(),
                keyword_args: vec![":background".to_string(), ":padding".to_string()],
            },
        )]);

        assert!(
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &metadata, &[]).is_none()
        );
    }

    #[test]
    fn contextual_keyword_pairing_ignores_nested_forms() {
        let mut buffer = Buffer::from_text(
            0,
            "*test*",
            "(box :on-click (lambda (x) (do x))\n  :backg",
        );
        buffer.cursor = (1, buffer.lines[1].len());
        let metadata = HashMap::from([(
            "box".to_string(),
            SymbolMetadata {
                signature: "(box :background color :on-click callback child ...)".to_string(),
                docs: "Layout container.".to_string(),
                keyword_args: vec![":background".to_string(), ":on-click".to_string()],
            },
        )]);

        let result =
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &metadata, &[]).unwrap();

        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].label, ":background");
    }

    #[test]
    fn c_highlights_comments_types_calls_and_numbers() {
        let buffer = Buffer::from_text(0, "*c*", "");
        let classes = |line: &str| {
            let chars = line.chars().collect::<Vec<_>>();
            highlight_line(&BufferMode::C, line, &[], &buffer)
                .into_iter()
                .map(|span| (chars[span.start..span.end].iter().collect::<String>(), span.class))
                .collect::<Vec<_>>()
        };
        let has = |line: &str, text: &str, class: TokenClass| {
            assert!(
                classes(line).contains(&(text.to_string(), class)),
                "{text:?} as {class:?} in {line:?}: {:?}",
                classes(line)
            );
        };
        let line = "    float32x4_t simd188 = vld1q_f32(t188 + i); /* extra */ x = 1.0e-5f;";
        has(line, "float32x4_t", TokenClass::Keyword);
        has(line, "vld1q_f32", TokenClass::Builtin);
        has(line, "/* extra */", TokenClass::Comment);
        has(line, "1.0e-5f", TokenClass::Number);
        assert!(!classes(line).iter().any(|(text, _)| text == "simd188" || text == "x"));
        has("  for (int i = 0; i < n; i += 1) { // loop", "for", TokenClass::Special);
        has("  for (int i = 0; i < n; i += 1) { // loop", "int", TokenClass::Keyword);
        has("  for (int i = 0; i < n; i += 1) { // loop", "// loop", TokenClass::Comment);
        has("#include <math.h>", "#include", TokenClass::Special);
        has("#include <math.h>", "<math.h>", TokenClass::String);
        has("printf(\"a // b\\n\", 'c', 0x1F - 2);", "\"a // b\\n\"", TokenClass::String);
        has("printf(\"a // b\\n\", 'c', 0x1F - 2);", "0x1F", TokenClass::Number);
        has("printf(\"a // b\\n\", 'c', 0x1F - 2);", "2", TokenClass::Number);
        has("a /* open", "/* open", TokenClass::Comment);
        has("a /**/ b(", "/**/", TokenClass::Comment);
    }

    #[test]
    fn dgenlisp_highlights_param_keywords() {
        let buffer = Buffer::from_text(0, "*test*", "(param freq @default 440)");
        let spans = highlight_line(&BufferMode::DGenLisp, &buffer.lines[0], &[], &buffer);
        assert!(
            spans
                .iter()
                .any(|span| span.class == super::TokenClass::Keyword)
        );
        assert!(
            spans
                .iter()
                .any(|span| span.class == super::TokenClass::Special)
        );
    }

    #[test]
    fn dgenlisp_completion_uses_generated_operator_manifest() {
        let mut buffer = Buffer::from_text(0, "*dsp*", "(polyb");
        buffer.cursor = (0, 6);
        let result = completion_match(
            &BufferMode::DGenLisp,
            &buffer,
            &[String::from("polybook-from-eseqlisp-runtime")],
            &HashMap::new(),
            &[],
        )
        .expect("DGenLisp manifest should provide polyblep completions");
        let polyblep = result
            .items
            .iter()
            .find(|item| item.label == "polyblep")
            .expect("polyblep completion");

        assert_eq!(polyblep.category.as_deref(), Some("macro"));
        assert_eq!(polyblep.signature.as_deref(), Some("(polyblep phase freq)"));
        assert!(
            polyblep
                .docs
                .as_deref()
                .is_some_and(|docs| !docs.is_empty())
        );
        assert!(
            !result
                .items
                .iter()
                .any(|item| item.label == "polybook-from-eseqlisp-runtime"),
            "ESeqLisp runtime symbols must not leak into DGenLisp buffers"
        );
    }

    #[test]
    fn eseqlisp_completion_does_not_include_dgenlisp_manifest_symbols() {
        let mut buffer = Buffer::from_text(0, "*ui*", "(polyb");
        buffer.cursor = (0, 6);

        assert!(
            completion_match(&BufferMode::ESeqLisp, &buffer, &[], &HashMap::new(), &[]).is_none(),
            "ESeqLisp buffers should complete from ESeqLisp symbols, not DGenLisp"
        );
    }

    #[test]
    fn completion_labels_match_completion_candidate_labels() {
        let buffer = Buffer::from_text(0, "*dsp*", "(def local 1)");
        let runtime = vec![String::from("seq-step")];
        for mode in [
            BufferMode::DGenLisp,
            BufferMode::ESeqLisp,
            BufferMode::Named("custom".to_string()),
        ] {
            let expected = completion_candidates(&mode, &runtime, &buffer)
                .into_iter()
                .map(|item| item.label)
                .collect::<HashSet<_>>();
            let actual = completion_labels(&mode, &runtime, &buffer)
                .into_iter()
                .map(Cow::into_owned)
                .collect::<HashSet<_>>();
            assert_eq!(
                actual, expected,
                "highlighting must see the same names as completion in {mode:?}"
            );
        }
    }

    #[test]
    fn batch_highlight_matches_single_line_highlight() {
        let buffer = Buffer::from_text(0, "*test*", "(def local 1)\n(local seq-step)");
        let symbols = vec![String::from("seq-step")];
        let batched = highlight_lines(
            &BufferMode::ESeqLisp,
            buffer.lines.iter(),
            &symbols,
            &buffer,
        );
        let single = buffer
            .lines
            .iter()
            .map(|line| highlight_line(&BufferMode::ESeqLisp, line, &symbols, &buffer))
            .collect::<Vec<_>>();
        assert_eq!(batched, single);
    }

    #[test]
    fn highlighting_uses_character_columns_for_unicode_text() {
        let line = "RET open/create  C-a project ✓  C-i every session ★  C-j init.lisp";
        let buffer = Buffer::from_text(0, "*packages*", line);
        let spans = highlight_line(&BufferMode::ESeqLisp, line, &[], &buffer);
        let char_len = line.chars().count();
        assert!(spans
            .iter()
            .all(|span| span.start <= span.end && span.end <= char_len));

        let source = "(def café ★)";
        let buffer = Buffer::from_text(0, "*unicode*", source);
        let spans = highlight_line(&BufferMode::ESeqLisp, source, &[], &buffer);
        assert!(spans.iter().any(|span| {
            span.class == TokenClass::Special && span.start == 1 && span.end == 4
        }));
    }

    #[test]
    fn symbol_prefix_uses_character_columns_for_unicode_symbols() {
        assert_eq!(
            symbol_prefix("(λValue", 7),
            Some((1, "λvalue".to_string()))
        );
    }

    #[test]
    fn runtime_metadata_is_attached_to_completion_items() {
        let mut buffer = Buffer::from_text(0, "*test*", "(seq-");
        buffer.cursor = (0, 5);
        let mut metadata = HashMap::new();
        metadata.insert(
            "seq-step".to_string(),
            SymbolMetadata {
                signature: "(seq-step step)".to_string(),
                docs: "Return a step snapshot.".to_string(),
                keyword_args: Vec::new(),
            },
        );
        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &[String::from("seq-step")],
            &metadata,
            &[],
        )
        .unwrap();
        let item = result
            .items
            .iter()
            .find(|item| item.label == "seq-step")
            .unwrap();
        assert_eq!(item.signature.as_deref(), Some("(seq-step step)"));
        assert_eq!(item.docs.as_deref(), Some("Return a step snapshot."));
    }

    #[test]
    fn completion_matches_runtime_symbols_case_insensitively() {
        let mut buffer = Buffer::from_text(0, "*test*", "(MODU");
        buffer.cursor = (0, 5);
        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &[String::from("MODUM_DELAY")],
            &HashMap::new(),
            &[],
        )
        .unwrap();
        assert!(result.items.iter().any(|item| item.label == "MODUM_DELAY"));
    }

    #[test]
    fn completion_keeps_exact_special_form_match_visible() {
        let mut buffer = Buffer::from_text(0, "*test*", "(def");
        buffer.cursor = (0, 4);
        let result = completion_match(
            &BufferMode::ESeqLisp,
            &buffer,
            &[],
            &HashMap::new(),
            &[],
        )
        .expect("exact special form should still produce a completion item");

        assert!(result.items.iter().any(|item| item.label == "def"));
    }
}
