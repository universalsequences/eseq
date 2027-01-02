//! Fault-tolerant reading. The app's parser stops at the first error, which
//! is right for evaluation and useless while someone is typing, so this
//! builds the same `Expr` tree from the same tokens, closing what is left
//! open and reporting each problem where it is.

use eseqlisp::parser::{Expr, ExprKind, FUNCTION_FORM, Parser, SourceOrigin, SourceSpan, SpannedToken, Token};

#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxError {
    pub start: usize,
    pub end: usize,
    pub message: String,
}

pub struct Parsed {
    pub forms: Vec<Expr>,
    pub errors: Vec<SyntaxError>,
}

pub fn parse(text: &str) -> Parsed {
    let (tokens, mut errors) = tokenize(text);
    let mut reader = Reader { text, tokens: &tokens, pos: 0, recover: false, unbalanced: false, errors: Vec::new() };
    let mut forms = reader.read_all();
    if reader.unbalanced {
        // A `(` in column 0 almost always starts a new
        // top-level form, so read again with that as the recovery point: the
        // error lands on the form that is broken, and the ones after it
        // still parse.
        reader = Reader { text, tokens: &tokens, pos: 0, recover: true, unbalanced: false, errors: Vec::new() };
        forms = reader.read_all();
    }
    errors.extend(reader.errors);
    Parsed { forms, errors }
}

/// Tokens with the app's tokenizer. It fails (without a position) only on a
/// malformed number; the line holding one is blanked and the rest retried.
fn tokenize(text: &str) -> (Vec<SpannedToken>, Vec<SyntaxError>) {
    let mut source = text.to_string();
    let mut errors = Vec::new();
    let tokens = loop {
        match Parser::new(source.clone()).parse_spanned() {
            Ok(tokens) => break tokens,
            Err(_) => {
                let (start, end) = first_bad_line(&source);
                errors.push(SyntaxError { start, end, message: "malformed number".into() });
                source.replace_range(start..end, &" ".repeat(end - start));
            }
        }
    };
    // The tokenizer ends an unclosed string at the end of the file.
    if let Some(SpannedToken { token: Token::String(_), span }) = tokens.last()
        && !is_closed_string(&text[span.start_byte..span.end_byte])
    {
        let start = span.start_byte;
        errors.push(SyntaxError { start, end: start + 1, message: "string is never closed".into() });
    }
    (tokens, errors)
}

fn is_closed_string(literal: &str) -> bool {
    let mut bytes = literal.bytes().skip(1);
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => return true,
            b'\\' => {
                bytes.next();
            }
            _ => {}
        }
    }
    false
}

/// Binary search for the first line whose prefix no longer tokenizes.
fn first_bad_line(source: &str) -> (usize, usize) {
    let mut ends: Vec<usize> = source.match_indices('\n').map(|(at, _)| at).collect();
    ends.push(source.len());
    let bad = ends.partition_point(|&end| Parser::new(source[..end].to_string()).parse_spanned().is_ok());
    let bad = bad.min(ends.len() - 1);
    let start = if bad == 0 { 0 } else { ends[bad - 1] + 1 };
    (start, ends[bad])
}

struct Reader<'a> {
    text: &'a str,
    tokens: &'a [SpannedToken],
    pos: usize,
    recover: bool,
    /// Met a `(` or `)` without its partner.
    unbalanced: bool,
    errors: Vec<SyntaxError>,
}

impl Reader<'_> {
    fn read_all(&mut self) -> Vec<Expr> {
        let mut forms = Vec::new();
        while let Some(token) = self.tokens.get(self.pos) {
            if token.token == Token::RightParen {
                self.unbalanced = true;
                self.error(token.span.start_byte, token.span.end_byte, "nothing to close here");
                self.pos += 1;
            } else if let Some(form) = self.read() {
                forms.push(form);
            }
        }
        forms
    }

    fn error(&mut self, start: usize, end: usize, message: &str) {
        self.errors.push(SyntaxError { start, end, message: message.into() });
    }

    fn at_top_level_paren(&self, span: &SourceSpan) -> bool {
        self.recover && (span.start_byte == 0 || self.text.as_bytes()[span.start_byte - 1] == b'\n')
    }

    fn read(&mut self) -> Option<Expr> {
        let token = self.tokens.get(self.pos)?.clone();
        let (start, end) = (token.span.start_byte, token.span.end_byte);
        self.pos += 1;
        let kind = match token.token {
            Token::Number(value) => ExprKind::Number(value),
            Token::String(value) => ExprKind::String(value),
            Token::Symbol(value) => ExprKind::Symbol(value),
            Token::Keyword(value) => ExprKind::Keyword(value),
            Token::LeftParen => return Some(self.read_list(start)),
            Token::Pipe => return self.read_lambda(start),
            Token::Quote => {
                let inner = self.read_operand(start, end)?;
                let to = inner.origin.primary_span.end_byte;
                let kind = match inner.kind {
                    ExprKind::Symbol(value) => ExprKind::QuoteSymbol(value),
                    ExprKind::List(items) => ExprKind::QuoteList(items),
                    _ => {
                        self.error(start, to, "only a symbol or a list can be quoted");
                        return Some(inner);
                    }
                };
                return Some(expr(kind, start, to));
            }
            Token::Backtick => return self.read_wrapped(start, end, ExprKind::Quasiquote),
            Token::Comma => return self.read_wrapped(start, end, ExprKind::Unquote),
            Token::CommaAt => return self.read_wrapped(start, end, ExprKind::UnquoteSplicing),
            Token::HashQuote => {
                let inner = self.read_operand(start, end)?;
                let to = inner.origin.primary_span.end_byte;
                let head = expr(ExprKind::Symbol(FUNCTION_FORM.into()), start, end);
                return Some(expr(ExprKind::List(vec![head, inner]), start, to));
            }
            Token::RightParen => return None,
        };
        Some(expr(kind, start, end))
    }

    fn read_operand(&mut self, start: usize, end: usize) -> Option<Expr> {
        match self.tokens.get(self.pos) {
            Some(token) if token.token != Token::RightParen => self.read(),
            _ => {
                self.error(start, end, "expected a form after this");
                None
            }
        }
    }

    fn read_wrapped(&mut self, start: usize, end: usize, wrap: fn(Box<Expr>) -> ExprKind) -> Option<Expr> {
        let inner = self.read_operand(start, end)?;
        let to = inner.origin.primary_span.end_byte;
        Some(expr(wrap(Box::new(inner)), start, to))
    }

    fn read_list(&mut self, start: usize) -> Expr {
        let mut items: Vec<Expr> = Vec::new();
        loop {
            match self.tokens.get(self.pos) {
                Some(token) if token.token == Token::RightParen => {
                    self.pos += 1;
                    return expr(ExprKind::List(items), start, token.span.end_byte);
                }
                Some(token) if !(token.token == Token::LeftParen && self.at_top_level_paren(&token.span)) => {
                    items.extend(self.read());
                }
                next => {
                    // Unclosed: the form runs to whatever ended it, so that
                    // completion on a trailing blank is still inside it.
                    let end = next.map_or(self.text.len(), |token| token.span.start_byte);
                    self.unbalanced = true;
                    self.error(start, start + 1, "this `(` is never closed");
                    return expr(ExprKind::List(items), start, end);
                }
            }
        }
    }

    /// `|a b| body`, as the app reads it: `(lambda (a b) body)`.
    fn read_lambda(&mut self, start: usize) -> Option<Expr> {
        let mut args = Vec::new();
        let close = loop {
            match self.tokens.get(self.pos).cloned() {
                Some(token) if token.token == Token::Pipe => {
                    self.pos += 1;
                    break token.span.end_byte;
                }
                Some(token) if matches!(token.token, Token::Symbol(_) | Token::LeftParen) => args.extend(self.read()),
                _ => {
                    self.error(start, start + 1, "this `|` argument list is never closed");
                    return None;
                }
            }
        };
        let body = self.read_operand(start, close)?;
        let end = body.origin.primary_span.end_byte;
        let head = expr(ExprKind::Symbol("lambda".into()), start, start + 1);
        let args = expr(ExprKind::List(args), start, close);
        Some(expr(ExprKind::List(vec![head, args, body]), start, end))
    }
}

fn expr(kind: ExprKind, start: usize, end: usize) -> Expr {
    Expr::new(kind, SourceOrigin::new(SourceSpan::new(start, end)))
}

/// Byte offsets to LSP positions (zero-based line, UTF-16 column) and back.
pub struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        Self { starts }
    }

    pub fn position(&self, text: &str, offset: usize) -> (usize, usize) {
        // A file reread from disk may have changed under the offset.
        let offset = (0..=offset.min(text.len())).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0);
        let line = self.starts.partition_point(|&start| start <= offset) - 1;
        (line, text[self.starts[line]..offset].encode_utf16().count())
    }

    pub fn offset(&self, text: &str, line: usize, column: usize) -> usize {
        let Some(&start) = self.starts.get(line) else { return text.len() };
        let mut units = 0;
        for (at, ch) in text[start..].char_indices() {
            if units >= column || ch == '\n' {
                return start + at;
            }
            units += ch.len_utf16();
        }
        text.len()
    }
}
