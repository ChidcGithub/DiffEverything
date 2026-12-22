//! Practical pure-Rust parser for an HCL2 subset used by `.tf`, `.tfvars` and `.hcl` files.
//!
//! Output shape (deterministic JSON, both keys always present on every body node):
//!
//! ```json
//! {
//!   "attributes": { "<name>": <json_value> },
//!   "blocks": {
//!     "<block_type>": [
//!       { "labels": ["..."], "body": { "attributes": {}, "blocks": {} } }
//!     ]
//!   }
//! }
//! ```
//!
//! Literal values (strings, heredocs, numbers, booleans, null, lists, objects) are converted to
//! JSON. Expressions that cannot be evaluated without HCL evaluation semantics (traversals,
//! function calls, conditionals, operators, ...) are preserved as `{"$expr": "<raw text>"}`.
//! String interpolation `${...}` is preserved literally (not evaluated). Heredocs `<<EOF` and
//! `<<-EOF` are supported; `<<-` strips the common leading indentation. Block labels accept both
//! quoted strings and identifiers.

use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;

const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_ITEMS: usize = 500_000;
const MAX_BLOCK_LABELS: usize = 64;

/// Parse HCL text (UTF-8, optional BOM) into the deterministic JSON shape documented above.
pub fn parse_hcl(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "HCL input is too large ({} bytes, limit {MAX_INPUT_BYTES})",
            bytes.len()
        ));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|err| format!("invalid UTF-8 in HCL input: {err}"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.contains('\0') {
        return Err("invalid NUL byte in HCL input".to_string());
    }

    // Normalize line endings so expressions, comments and heredocs are platform independent.
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(c);
        }
    }

    let mut parser = Parser::new(normalized);
    parser.parse_file()
}

struct Parser {
    src: Vec<char>,
    pos: usize,
    depth: usize,
    items: usize,
}

impl Parser {
    fn new(src: String) -> Self {
        Self {
            src: src.chars().collect(),
            pos: 0,
            depth: 0,
            items: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.src.get(self.pos + offset).copied()
    }

    fn bump(&mut self) {
        self.pos += 1;
    }

    fn error_at(&self, pos: usize, msg: impl AsRef<str>) -> String {
        let upto = pos.min(self.src.len());
        let mut line = 1usize;
        let mut col = 1usize;
        for &ch in &self.src[..upto] {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        format!(
            "HCL parse error at line {line}, column {col}: {}",
            msg.as_ref()
        )
    }

    fn err<T>(&self, msg: impl AsRef<str>) -> Result<T, String> {
        Err(self.error_at(self.pos, msg))
    }

    fn bump_item(&mut self) -> Result<(), String> {
        self.items += 1;
        if self.items > MAX_ITEMS {
            return self.err("maximum item count exceeded");
        }
        Ok(())
    }

    fn parse_file(&mut self) -> Result<Value, String> {
        let root = self.parse_body()?;
        self.skip_trivia()?;
        if self.peek().is_some() {
            return self.err("unexpected stray token at top level");
        }
        Ok(root)
    }

    fn parse_body(&mut self) -> Result<Value, String> {
        let mut attributes: BTreeMap<String, Value> = BTreeMap::new();
        let mut blocks: BTreeMap<String, Vec<Value>> = BTreeMap::new();

        loop {
            self.skip_trivia()?;
            let c = match self.peek() {
                Some(c) => c,
                None => break,
            };
            if c == '}' {
                break;
            }
            if !is_ident_start(c) {
                return self.err(format!("unexpected stray token {c:?}"));
            }
            self.bump_item()?;
            let name = self.parse_ident()?;
            self.skip_inline_ws()?;

            if self.peek() == Some('=') {
                if attributes.contains_key(&name) {
                    return self.err(format!("duplicate attribute '{name}'"));
                }
                self.bump();
                self.skip_inline_ws()?;
                let value = self.parse_expr()?;
                self.skip_inline_ws()?;
                match self.peek() {
                    None | Some('\n') | Some('}') | Some('#') => {}
                    Some('/') if matches!(self.peek_at(1), Some('/') | Some('*')) => {}
                    Some(other) => {
                        return self.err(format!(
                            "unexpected stray token {other:?} after attribute '{name}'"
                        ));
                    }
                }
                attributes.insert(name, value);
                continue;
            }

            let mut labels: Vec<String> = Vec::new();
            loop {
                match self.peek() {
                    Some('{') => {
                        self.bump();
                        break;
                    }
                    Some('"') => {
                        if labels.len() >= MAX_BLOCK_LABELS {
                            return self.err("too many block labels");
                        }
                        labels.push(self.parse_quoted_string(false)?);
                        self.skip_inline_ws()?;
                    }
                    Some(c) if is_ident_start(c) => {
                        if labels.len() >= MAX_BLOCK_LABELS {
                            return self.err("too many block labels");
                        }
                        labels.push(self.parse_ident()?);
                        self.skip_inline_ws()?;
                    }
                    None | Some('\n') => {
                        return self.err(format!("expected '{{' to open block '{name}'"));
                    }
                    Some(other) => {
                        return self.err(format!(
                            "unexpected character {other:?} in block header for '{name}'"
                        ));
                    }
                }
            }

            self.depth += 1;
            if self.depth > MAX_DEPTH {
                self.depth -= 1;
                return self.err("maximum nesting depth exceeded");
            }
            let body_result = self.parse_body();
            self.depth -= 1;
            let body = body_result?;
            self.skip_trivia()?;
            if self.peek() != Some('}') {
                return self.err(format!("unterminated block '{name}' (expected '}}')"));
            }
            self.bump();
            let entry = json!({ "labels": labels, "body": body });
            blocks.entry(name).or_default().push(entry);
        }

        Ok(node_to_value(attributes, blocks))
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        let start = self.pos;
        match self.peek() {
            Some(c) if is_ident_start(c) => self.bump(),
            _ => return self.err("expected identifier"),
        }
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.bump();
            } else {
                break;
            }
        }
        Ok(self.src[start..self.pos].iter().collect())
    }

    // ---- trivia ----------------------------------------------------------------

    fn find_block_comment_end(&self, start: usize) -> Option<usize> {
        let mut i = start + 2;
        while i + 1 < self.src.len() {
            if self.src[i] == '*' && self.src[i + 1] == '/' {
                return Some(i + 2);
            }
            i += 1;
        }
        None
    }

    /// Skip spaces, tabs and same-line block comments. Line comments and newlines are left in
    /// place so callers can use them as expression terminators.
    fn skip_inline_ws(&mut self) -> Result<(), String> {
        loop {
            match self.peek() {
                Some(' ' | '\t') => self.bump(),
                Some('/') if self.peek_at(1) == Some('*') => {
                    let start = self.pos;
                    let Some(end) = self.find_block_comment_end(start) else {
                        return Err(self.error_at(start, "unterminated block comment"));
                    };
                    if self.src[start..end].contains(&'\n') {
                        // Multi-line block comments act like a line break for expressions.
                        return Ok(());
                    }
                    self.pos = end;
                }
                _ => return Ok(()),
            }
        }
    }

    /// Skip all whitespace and comments. Returns whether a newline was crossed.
    fn skip_trivia(&mut self) -> Result<bool, String> {
        let mut saw_newline = false;
        loop {
            match self.peek() {
                Some(' ' | '\t' | '\u{000b}' | '\u{000c}') => self.bump(),
                Some('\n') => {
                    self.bump();
                    saw_newline = true;
                }
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek_at(1) == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                Some('/') if self.peek_at(1) == Some('*') => {
                    let start = self.pos;
                    let Some(end) = self.find_block_comment_end(start) else {
                        return Err(self.error_at(start, "unterminated block comment"));
                    };
                    if self.src[start..end].contains(&'\n') {
                        saw_newline = true;
                    }
                    self.pos = end;
                }
                _ => break,
            }
        }
        Ok(saw_newline)
    }

    fn skip_line_comment_text(&mut self) {
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            self.bump();
        }
    }

    // ---- expressions -----------------------------------------------------------

    fn at_boundary(&self) -> bool {
        match self.peek() {
            None | Some('\n') | Some(',') | Some('}') | Some(']') | Some('#') => true,
            Some('/') => matches!(self.peek_at(1), Some('/') | Some('*')),
            _ => false,
        }
    }

    fn parse_expr(&mut self) -> Result<Value, String> {
        self.skip_inline_ws()?;
        match self.peek() {
            None | Some('\n' | ',' | '}' | ']' | '#') => {
                return self.err("expected expression");
            }
            Some('/') if matches!(self.peek_at(1), Some('/')) => {
                return self.err("expected expression");
            }
            _ => {}
        }

        if self.peek() == Some('<') && self.peek_at(1) == Some('<') {
            return Ok(Value::String(self.parse_heredoc()?));
        }

        let start = self.pos;
        if let Some(literal) = self.try_parse_literal()? {
            self.skip_inline_ws()?;
            if self.at_boundary() {
                return Ok(literal);
            }
        }
        self.pos = start;
        self.parse_raw_expr()
    }

    fn try_parse_literal(&mut self) -> Result<Option<Value>, String> {
        match self.peek() {
            Some('"') => Ok(Some(Value::String(self.parse_quoted_string(true)?))),
            Some('[') => Ok(Some(self.parse_list()?)),
            Some('{') => Ok(Some(self.parse_object()?)),
            Some(c) if c.is_ascii_digit() => Ok(Some(Value::Number(self.parse_number()?))),
            Some('-') if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => {
                Ok(Some(Value::Number(self.parse_number()?)))
            }
            Some(c) if is_ident_start(c) => {
                let save = self.pos;
                let word = self.parse_ident()?;
                let literal = match word.as_str() {
                    "true" => Some(Value::Bool(true)),
                    "false" => Some(Value::Bool(false)),
                    "null" => Some(Value::Null),
                    _ => None,
                };
                if literal.is_none() {
                    self.pos = save;
                }
                Ok(literal)
            }
            _ => Ok(None),
        }
    }

    fn parse_number(&mut self) -> Result<Number, String> {
        let start = self.pos;
        let mut is_float = false;
        if self.peek() == Some('-') {
            self.bump();
        }
        if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            return Err(self.error_at(start, "invalid number"));
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some('.') {
            if !matches!(self.peek_at(1), Some(c) if c.is_ascii_digit()) {
                return Err(self.error_at(start, "invalid number: expected digits after '.'"));
            }
            is_float = true;
            self.bump();
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                return Err(self.error_at(start, "invalid number: expected exponent digits"));
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                self.bump();
            }
        }
        let text: String = self.src[start..self.pos].iter().collect();
        if !is_float {
            if let Ok(value) = text.parse::<i64>() {
                return Ok(Number::from(value));
            }
            if let Ok(value) = text.parse::<u64>() {
                return Ok(Number::from(value));
            }
        }
        let value: f64 = text
            .parse()
            .map_err(|_| self.error_at(start, "invalid number"))?;
        if !value.is_finite() {
            return Err(self.error_at(start, "number out of range"));
        }
        Number::from_f64(value).ok_or_else(|| self.error_at(start, "number is not representable"))
    }

    fn parse_quoted_string(&mut self, allow_interpolation: bool) -> Result<String, String> {
        let quote_pos = self.pos;
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.error_at(quote_pos, "unterminated string literal")),
            };
            match c {
                '"' => {
                    self.bump();
                    return Ok(out);
                }
                '\n' => {
                    return Err(self.error_at(self.pos, "multi-line quoted string is not allowed"));
                }
                '\\' => {
                    self.bump();
                    let esc = match self.peek() {
                        Some(e) => e,
                        None => {
                            return Err(self.error_at(quote_pos, "unterminated string escape"));
                        }
                    };
                    self.bump();
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'u' => {
                            let cp = self.read_hex_escape(4)?;
                            out.push(self.unicode_scalar(cp)?);
                        }
                        'U' => {
                            let cp = self.read_hex_escape(8)?;
                            out.push(self.unicode_scalar(cp)?);
                        }
                        other => {
                            return Err(
                                self.error_at(self.pos, format!("invalid escape '\\{other}'"))
                            );
                        }
                    }
                }
                '$' if self.peek_at(1) == Some('{') => {
                    if !allow_interpolation {
                        return Err(
                            self.error_at(self.pos, "string interpolation is not allowed here")
                        );
                    }
                    self.bump();
                    out.push('$');
                    self.bump();
                    out.push('{');
                    self.copy_interpolation(&mut out)?;
                }
                other => {
                    out.push(other);
                    self.bump();
                }
            }
        }
    }

    fn read_hex_escape(&mut self, count: usize) -> Result<u32, String> {
        let mut value: u32 = 0;
        for _ in 0..count {
            let Some(c) = self.peek() else {
                return self.err("unterminated unicode escape");
            };
            let Some(digit) = c.to_digit(16) else {
                return self.err(format!("invalid hex digit {c:?} in unicode escape"));
            };
            self.bump();
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn unicode_scalar(&self, cp: u32) -> Result<char, String> {
        char::from_u32(cp)
            .ok_or_else(|| self.error_at(self.pos, format!("invalid unicode scalar U+{cp:X}")))
    }

    fn copy_interpolation(&mut self, out: &mut String) -> Result<(), String> {
        let mut depth = 1usize;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return self.err("unterminated string interpolation"),
            };
            match c {
                '"' => {
                    out.push('"');
                    self.bump();
                    loop {
                        let ch = match self.peek() {
                            Some(ch) => ch,
                            None => return self.err("unterminated string in interpolation"),
                        };
                        match ch {
                            '"' => {
                                out.push('"');
                                self.bump();
                                break;
                            }
                            '\\' => {
                                out.push('\\');
                                self.bump();
                                match self.peek() {
                                    Some(escaped) => {
                                        out.push(escaped);
                                        self.bump();
                                    }
                                    None => {
                                        return self
                                            .err("unterminated escape in interpolation string");
                                    }
                                }
                            }
                            '\n' => {
                                return self
                                    .err("multi-line string inside interpolation is not allowed");
                            }
                            other => {
                                out.push(other);
                                self.bump();
                            }
                        }
                    }
                }
                '{' => {
                    depth += 1;
                    out.push('{');
                    self.bump();
                }
                '}' => {
                    depth -= 1;
                    out.push('}');
                    self.bump();
                    if depth == 0 {
                        return Ok(());
                    }
                }
                other => {
                    out.push(other);
                    self.bump();
                }
            }
        }
    }

    fn parse_heredoc(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.bump(); // <
        self.bump(); // <
        let indented = if self.peek() == Some('-') {
            self.bump();
            true
        } else {
            false
        };
        if !matches!(self.peek(), Some(c) if is_ident_start(c)) {
            return Err(self.error_at(start, "invalid heredoc marker"));
        }
        let marker = self.parse_ident()?;
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.bump();
        }
        if self.peek() != Some('\n') {
            return Err(self.error_at(start, "heredoc marker must be followed by a newline"));
        }
        self.bump();

        let mut lines: Vec<String> = Vec::new();
        loop {
            let line_start = self.pos;
            while let Some(c) = self.peek() {
                if c == '\n' {
                    break;
                }
                self.bump();
            }
            let line: String = self.src[line_start..self.pos].iter().collect();
            let is_terminator = if indented {
                line.trim_start_matches([' ', '\t'])
                    .trim_end_matches([' ', '\t'])
                    == marker
            } else {
                line.trim_end_matches([' ', '\t']) == marker
            };
            if is_terminator {
                return Ok(render_heredoc(lines, indented));
            }
            if self.peek() != Some('\n') {
                return Err(self.error_at(
                    start,
                    format!("unterminated heredoc (expected terminator '{marker}')"),
                ));
            }
            self.bump();
            lines.push(line);
        }
    }

    fn parse_list(&mut self) -> Result<Value, String> {
        self.bump(); // [
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return self.err("maximum nesting depth exceeded");
        }
        let result = self.parse_list_body();
        self.depth -= 1;
        result
    }

    fn parse_list_body(&mut self) -> Result<Value, String> {
        let mut items: Vec<Value> = Vec::new();
        self.skip_trivia()?;
        if self.peek() == Some(']') {
            self.bump();
            return Ok(Value::Array(items));
        }
        loop {
            self.bump_item()?;
            items.push(self.parse_expr()?);
            self.skip_inline_ws()?;
            self.skip_trivia()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                    self.skip_trivia()?;
                    if self.peek() == Some(']') {
                        self.bump();
                        return Ok(Value::Array(items));
                    }
                }
                Some(']') => {
                    self.bump();
                    return Ok(Value::Array(items));
                }
                None => return self.err("unterminated list (expected ']')"),
                Some(other) => {
                    return self.err(format!("expected ',' or ']' in list, found {other:?}"));
                }
            }
        }
    }

    fn parse_object(&mut self) -> Result<Value, String> {
        self.bump(); // {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return self.err("maximum nesting depth exceeded");
        }
        let result = self.parse_object_body();
        self.depth -= 1;
        result
    }

    fn parse_object_body(&mut self) -> Result<Value, String> {
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        self.skip_trivia()?;
        if self.peek() == Some('}') {
            self.bump();
            return Ok(map_to_value(map));
        }
        loop {
            self.bump_item()?;
            let key = match self.peek() {
                Some('"') => self.parse_quoted_string(true)?,
                Some(c) if is_ident_start(c) => self.parse_ident()?,
                None => return self.err("unterminated object (expected '}')"),
                Some(other) => {
                    return self.err(format!("expected object key, found {other:?}"));
                }
            };
            self.skip_inline_ws()?;
            match self.peek() {
                Some('=' | ':') => self.bump(),
                Some(other) => {
                    return self.err(format!(
                        "expected '=' or ':' after object key, found {other:?}"
                    ));
                }
                None => return self.err("unterminated object after key"),
            }
            self.skip_trivia()?;
            let value = self.parse_expr()?;
            map.insert(key, value);
            self.skip_inline_ws()?;
            match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(map_to_value(map));
                }
                Some(',') => {
                    self.bump();
                    self.skip_trivia()?;
                    if self.peek() == Some('}') {
                        self.bump();
                        return Ok(map_to_value(map));
                    }
                }
                Some('\n' | '#') => {
                    self.skip_trivia()?;
                }
                Some('/') if matches!(self.peek_at(1), Some('/') | Some('*')) => {
                    self.skip_trivia()?;
                }
                None => return self.err("unterminated object (expected '}')"),
                Some(other) => {
                    return self.err(format!(
                        "expected ',' or newline or '}}' in object, found {other:?}"
                    ));
                }
            }
            if self.peek() == Some('}') {
                self.bump();
                return Ok(map_to_value(map));
            }
            if self.peek().is_none() {
                return self.err("unterminated object (expected '}')");
            }
        }
    }

    /// Capture an unevaluated expression up to a top-level `,`, newline, `}` or `]`, respecting
    /// comments, strings, heredocs and nested delimiters.
    fn parse_raw_expr(&mut self) -> Result<Value, String> {
        let start = self.pos;
        let mut stack: Vec<char> = Vec::new();
        let mut end = self.pos;

        while let Some(c) = self.peek() {
            if stack.is_empty() && matches!(c, '\n' | ',' | '}' | ']') {
                break;
            }
            match c {
                '"' => {
                    self.parse_quoted_string(true)?;
                    end = self.pos;
                }
                '<' if self.peek_at(1) == Some('<') => {
                    self.parse_heredoc()?;
                    end = self.pos;
                }
                '#' => {
                    if stack.is_empty() {
                        break;
                    }
                    self.skip_line_comment_text();
                    end = self.pos;
                }
                '/' if self.peek_at(1) == Some('/') => {
                    if stack.is_empty() {
                        break;
                    }
                    self.skip_line_comment_text();
                    end = self.pos;
                }
                '/' if self.peek_at(1) == Some('*') => {
                    let comment_start = self.pos;
                    let Some(close) = self.find_block_comment_end(comment_start) else {
                        return Err(self.error_at(comment_start, "unterminated block comment"));
                    };
                    let has_newline = self.src[comment_start..close].contains(&'\n');
                    if stack.is_empty() {
                        if has_newline {
                            break;
                        }
                        let mut p = close;
                        while p < self.src.len() && matches!(self.src[p], ' ' | '\t') {
                            p += 1;
                        }
                        let trailing = p >= self.src.len()
                            || matches!(self.src[p], '\n' | ',' | '}' | ']' | '#')
                            || (self.src[p] == '/'
                                && p + 1 < self.src.len()
                                && matches!(self.src[p + 1], '/' | '*'));
                        if trailing {
                            break;
                        }
                    }
                    self.pos = close;
                    end = close;
                }
                '(' => {
                    if self.depth + stack.len() >= MAX_DEPTH {
                        return self.err("maximum expression nesting depth exceeded");
                    }
                    stack.push(')');
                    self.bump();
                    end = self.pos;
                }
                '[' => {
                    if self.depth + stack.len() >= MAX_DEPTH {
                        return self.err("maximum expression nesting depth exceeded");
                    }
                    stack.push(']');
                    self.bump();
                    end = self.pos;
                }
                '{' => {
                    if self.depth + stack.len() >= MAX_DEPTH {
                        return self.err("maximum expression nesting depth exceeded");
                    }
                    stack.push('}');
                    self.bump();
                    end = self.pos;
                }
                ')' | ']' | '}' => match stack.last().copied() {
                    Some(expected) if expected == c => {
                        stack.pop();
                        self.bump();
                        end = self.pos;
                    }
                    Some(_) => {
                        return self.err(format!("mismatched delimiter '{c}' in expression"));
                    }
                    None => {
                        if c == ')' {
                            return self.err("unexpected ')' in expression");
                        }
                        break;
                    }
                },
                '=' => {
                    let prev = if self.pos > start {
                        Some(self.src[self.pos - 1])
                    } else {
                        None
                    };
                    let next = self.peek_at(1);
                    if stack.is_empty()
                        && next != Some('=')
                        && !matches!(prev, Some('=' | '!' | '<' | '>'))
                    {
                        return self.err("unexpected '=' in expression");
                    }
                    self.bump();
                    end = self.pos;
                }
                ';' if stack.is_empty() => {
                    return self.err("unexpected ';' in expression");
                }
                '\n' => {
                    // Only reachable inside nested delimiters; newlines are allowed there.
                    self.bump();
                }
                _ => {
                    self.bump();
                    end = self.pos;
                }
            }
        }

        if !stack.is_empty() {
            return Err(self.error_at(start, "unterminated expression: unclosed delimiter"));
        }
        let raw: String = self.src[start..end].iter().collect();
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(self.error_at(start, "expected expression"));
        }
        let mut obj = Map::new();
        obj.insert("$expr".to_string(), Value::String(raw.to_string()));
        Ok(Value::Object(obj))
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn map_to_value(map: BTreeMap<String, Value>) -> Value {
    let mut object = Map::new();
    for (key, value) in map {
        object.insert(key, value);
    }
    Value::Object(object)
}

fn node_to_value(
    attributes: BTreeMap<String, Value>,
    blocks: BTreeMap<String, Vec<Value>>,
) -> Value {
    let mut attrs = Map::new();
    for (key, value) in attributes {
        attrs.insert(key, value);
    }
    let mut block_map = Map::new();
    for (key, entries) in blocks {
        block_map.insert(key, Value::Array(entries));
    }
    let mut node = Map::new();
    node.insert("attributes".to_string(), Value::Object(attrs));
    node.insert("blocks".to_string(), Value::Object(block_map));
    Value::Object(node)
}

fn render_heredoc(lines: Vec<String>, strip_indent: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let lines = if strip_indent {
        let mut min_indent = usize::MAX;
        for line in &lines {
            let leading = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let total = line.chars().count();
            if leading < total {
                min_indent = min_indent.min(leading);
            }
        }
        if min_indent == usize::MAX {
            min_indent = 0;
        }
        lines
            .into_iter()
            .map(|line| {
                let mut remaining = min_indent;
                let mut out = String::new();
                for ch in line.chars() {
                    if remaining > 0 && (ch == ' ' || ch == '\t') {
                        remaining -= 1;
                        continue;
                    }
                    remaining = 0;
                    out.push(ch);
                }
                out
            })
            .collect::<Vec<_>>()
    } else {
        lines
    };
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/config_formats.rs"]
mod tests;
