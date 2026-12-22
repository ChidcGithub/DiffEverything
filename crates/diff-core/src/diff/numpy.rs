//! Parser for NumPy `.npy` array files.
//!
//! The header of an `.npy` file is a Python dict literal. Instead of executing
//! or evaluating Python, this module parses a strict subset of Python literals
//! (strings, booleans, integers, tuples and lists) with bounded recursion and
//! size limits.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAGIC: &[u8; 6] = b"\x93NUMPY";
const MAX_HEADER_LEN: u64 = 1024 * 1024;
const MAX_HEADER_DEPTH: usize = 16;

/// Parse a NumPy `.npy` file into a JSON summary.
pub fn parse_npy(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 10 || bytes.get(..6) != Some(MAGIC.as_slice()) {
        return Err("not a NumPy .npy file: bad magic or truncated header".to_string());
    }

    let major = bytes[6];
    let minor = bytes[7];
    if !matches!((major, minor), (1, 0) | (2, 0) | (3, 0)) {
        return Err(format!(
            "unsupported .npy version {major}.{minor} (supported: 1.0, 2.0, 3.0)"
        ));
    }

    let (header_len, header_start) = if major == 1 {
        let len = u64::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        (len, 10usize)
    } else {
        if bytes.len() < 12 {
            return Err("truncated .npy version 2/3 header length".to_string());
        }
        let len = u64::from(u32::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11],
        ]));
        (len, 12usize)
    };

    if header_len == 0 {
        return Err("empty .npy header".to_string());
    }
    if header_len > MAX_HEADER_LEN {
        return Err(format!(
            ".npy header length {header_len} exceeds limit of {MAX_HEADER_LEN} bytes"
        ));
    }
    let header_len_usize =
        usize::try_from(header_len).map_err(|_| ".npy header length is too large".to_string())?;
    let header_end = header_start
        .checked_add(header_len_usize)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| {
            format!(
                "truncated .npy header: declared {header_len} bytes, only {} remain",
                bytes.len().saturating_sub(header_start)
            )
        })?;
    let header_bytes = &bytes[header_start..header_end];

    let header_text: String = if major == 3 {
        std::str::from_utf8(header_bytes)
            .map_err(|_| ".npy version 3 header is not valid UTF-8".to_string())?
            .to_string()
    } else {
        // Version 1/2 headers are Latin-1 encoded per the NumPy format spec.
        header_bytes.iter().map(|&byte| char::from(byte)).collect()
    };

    let mut parser = HeaderParser::new(&header_text);
    let dict = parser.parse_dict()?;

    let mut descr = None;
    let mut fortran_order = None;
    let mut shape_value = None;
    for (key, value) in dict {
        match key.as_str() {
            "descr" => descr = Some(value),
            "fortran_order" => fortran_order = Some(value),
            "shape" => shape_value = Some(value),
            other => {
                return Err(format!("unexpected key '{other}' in .npy header"));
            }
        }
    }

    let descr = descr.ok_or_else(|| "missing 'descr' in .npy header".to_string())?;
    let fortran_order =
        match fortran_order.ok_or_else(|| "missing 'fortran_order' in .npy header".to_string())? {
            HeaderValue::Bool(value) => value,
            _ => return Err("'fortran_order' must be True or False".to_string()),
        };
    let shape_value = shape_value.ok_or_else(|| "missing 'shape' in .npy header".to_string())?;
    let shape_tuple = match shape_value {
        HeaderValue::Tuple(items) => items,
        _ => return Err("'shape' must be a tuple of non-negative integers".to_string()),
    };

    let mut shape = Vec::with_capacity(shape_tuple.len());
    let mut element_count: u64 = 1;
    for item in shape_tuple {
        let dimension = match item {
            HeaderValue::Int(value) if value >= 0 => {
                u64::try_from(value).map_err(|_| "shape dimension exceeds u64 range".to_string())?
            }
            HeaderValue::Int(_) => {
                return Err("'shape' contains a negative dimension".to_string());
            }
            _ => return Err("'shape' must contain only integers".to_string()),
        };
        element_count = element_count
            .checked_mul(dimension)
            .ok_or_else(|| "shape element count overflows u64".to_string())?;
        shape.push(Value::from(dimension));
    }

    let itemsize = dtype_itemsize(&descr)?;
    let dtype_json = header_value_to_json(&descr)?;
    if itemsize == 0 {
        return Err("dtype has zero item size".to_string());
    }
    let expected_bytes = itemsize
        .checked_mul(element_count)
        .ok_or_else(|| "array byte size overflows u64".to_string())?;
    let payload = &bytes[header_end..];
    let actual_bytes =
        u64::try_from(payload.len()).map_err(|_| "payload length exceeds u64".to_string())?;
    if expected_bytes != actual_bytes {
        return Err(format!(
            ".npy payload length mismatch: dtype '{dtype_json}' with shape {:?} expects {expected_bytes} bytes, found {actual_bytes}",
            shape.iter().filter_map(Value::as_u64).collect::<Vec<_>>()
        ));
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("npy".to_string()));
    out.insert("data_offset".to_string(), Value::from(header_end as u64));
    out.insert(
        "version".to_string(),
        Value::Array(vec![Value::from(major), Value::from(minor)]),
    );
    out.insert("dtype".to_string(), dtype_json);
    out.insert("fortran_order".to_string(), Value::Bool(fortran_order));
    out.insert("shape".to_string(), Value::Array(shape));
    out.insert("element_count".to_string(), Value::from(element_count));
    out.insert("data_bytes".to_string(), Value::from(actual_bytes));
    out.insert(
        "data_sha256".to_string(),
        Value::String(hex_digest(payload)),
    );
    if let HeaderValue::Str(descr_text) = &descr
        && let Some((scalar, endian)) = crate::diff::tensor_stats::numpy_scalar_type(descr_text)
        && let Some(stats) = crate::diff::tensor_stats::summarize_raw(payload, scalar, endian)
    {
        out.insert(
            "scalar_type".to_string(),
            Value::String(scalar.label().to_string()),
        );
        out.insert("stats".to_string(), stats);
    }
    Ok(Value::Object(out))
}

fn hex_digest(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Debug, Clone)]
enum HeaderValue {
    Str(String),
    Bool(bool),
    Int(i128),
    Tuple(Vec<HeaderValue>),
    List(Vec<HeaderValue>),
}

fn header_value_to_json(value: &HeaderValue) -> Result<Value, String> {
    match value {
        HeaderValue::Str(text) => Ok(Value::String(text.clone())),
        HeaderValue::Bool(flag) => Ok(Value::Bool(*flag)),
        HeaderValue::Int(number) => {
            if let Ok(signed) = i64::try_from(*number) {
                Ok(Value::from(signed))
            } else if let Ok(unsigned) = u64::try_from(*number) {
                Ok(Value::from(unsigned))
            } else {
                Err("header integer is out of range".to_string())
            }
        }
        HeaderValue::Tuple(items) | HeaderValue::List(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(header_value_to_json(item)?);
            }
            Ok(Value::Array(values))
        }
    }
}

fn dtype_itemsize(value: &HeaderValue) -> Result<u64, String> {
    match value {
        HeaderValue::Str(text) => parse_dtype_string(text),
        HeaderValue::List(fields) => {
            if fields.is_empty() {
                return Err("structured dtype has no fields".to_string());
            }
            let mut total: u64 = 0;
            for field in fields {
                let parts = match field {
                    HeaderValue::Tuple(parts) => parts,
                    _ => {
                        return Err(
                            "structured dtype entries must be (name, descr[, shape]) tuples"
                                .to_string(),
                        );
                    }
                };
                if parts.len() != 2 && parts.len() != 3 {
                    return Err(
                        "structured dtype entries must be (name, descr[, shape]) tuples"
                            .to_string(),
                    );
                }
                match &parts[0] {
                    HeaderValue::Str(name) if !name.is_empty() => {}
                    _ => {
                        return Err(
                            "structured dtype field name must be a non-empty string".to_string()
                        );
                    }
                }
                let mut size = dtype_itemsize(&parts[1])?;
                if parts.len() == 3 {
                    let shape = shape_dimensions(&parts[2])?;
                    let mut count: u64 = 1;
                    for dim in shape {
                        count = count.checked_mul(dim).ok_or_else(|| {
                            "structured dtype subarray size overflows".to_string()
                        })?;
                    }
                    size = size
                        .checked_mul(count)
                        .ok_or_else(|| "structured dtype field size overflows".to_string())?;
                }
                total = total
                    .checked_add(size)
                    .ok_or_else(|| "structured dtype size overflows".to_string())?;
            }
            if total == 0 {
                return Err("structured dtype has zero item size".to_string());
            }
            Ok(total)
        }
        HeaderValue::Tuple(parts) if parts.len() == 2 => {
            // Subarray dtype: (base_descr, shape).
            let base = dtype_itemsize(&parts[0])?;
            let shape = shape_dimensions(&parts[1])?;
            let mut count: u64 = 1;
            for dim in shape {
                count = count
                    .checked_mul(dim)
                    .ok_or_else(|| "dtype subarray size overflows".to_string())?;
            }
            let size = base
                .checked_mul(count)
                .ok_or_else(|| "dtype subarray size overflows".to_string())?;
            if size == 0 {
                return Err("dtype has zero item size".to_string());
            }
            Ok(size)
        }
        _ => Err("invalid 'descr' value in .npy header".to_string()),
    }
}

fn shape_dimensions(value: &HeaderValue) -> Result<Vec<u64>, String> {
    let items = match value {
        HeaderValue::Tuple(items) | HeaderValue::List(items) => items,
        _ => return Err("dtype subarray shape must be a tuple of integers".to_string()),
    };
    let mut dims = Vec::with_capacity(items.len());
    for item in items {
        match item {
            HeaderValue::Int(n) if *n >= 0 => dims.push(
                u64::try_from(*n).map_err(|_| "dtype shape dimension exceeds u64".to_string())?,
            ),
            _ => return Err("dtype subarray shape must contain non-negative integers".to_string()),
        }
    }
    Ok(dims)
}

fn parse_dtype_string(descr: &str) -> Result<u64, String> {
    let bytes = descr.as_bytes();
    if bytes.is_empty() {
        return Err("empty dtype description".to_string());
    }
    let mut index = 0usize;
    if matches!(bytes[0], b'<' | b'>' | b'=' | b'|') {
        index = 1;
    }
    let Some(&kind_byte) = bytes.get(index) else {
        return Err(format!("malformed dtype '{descr}'"));
    };
    let kind = kind_byte as char;
    index += 1;

    let mut digit_end = index;
    while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if digit_end != bytes.len() {
        return Err(format!("unsupported dtype '{descr}'"));
    }
    let explicit_size = if index < bytes.len() {
        let mut value: u64 = 0;
        for &byte in &bytes[index..] {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(byte - b'0')))
                .ok_or_else(|| format!("dtype '{descr}' item size overflows"))?;
        }
        Some(value)
    } else {
        None
    };

    let itemsize = match kind {
        '?' => {
            if explicit_size.is_some_and(|size| size != 1) {
                return Err(format!("invalid bool dtype '{descr}'"));
            }
            1
        }
        'b' => explicit_size.unwrap_or(1),
        'i' | 'u' => explicit_size.unwrap_or(4),
        'f' => explicit_size.unwrap_or(8),
        'c' => explicit_size.unwrap_or(16),
        'm' | 'M' => explicit_size.unwrap_or(8),
        'O' => explicit_size.unwrap_or(8),
        'S' => explicit_size.unwrap_or(1),
        'U' => explicit_size
            .unwrap_or(1)
            .checked_mul(4)
            .ok_or_else(|| format!("dtype '{descr}' item size overflows"))?,
        'V' => explicit_size.ok_or_else(|| format!("void dtype '{descr}' needs an item size"))?,
        _ => return Err(format!("unsupported dtype '{descr}'")),
    };
    if itemsize == 0 {
        return Err(format!("dtype '{descr}' has zero item size"));
    }
    Ok(itemsize)
}

struct HeaderParser {
    chars: Vec<char>,
    pos: usize,
}

impl HeaderParser {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(ch) if ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n')
        {
            self.pos += 1;
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.bump() {
            Some(ch) if ch == expected => Ok(()),
            Some(ch) => Err(format!(
                "expected '{expected}' in .npy header, found '{ch}'"
            )),
            None => Err(format!(
                "unexpected end of .npy header, expected '{expected}'"
            )),
        }
    }

    fn parse_dict(&mut self) -> Result<BTreeMap<String, HeaderValue>, String> {
        self.skip_whitespace();
        self.expect('{')?;
        let mut dict = BTreeMap::new();
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                None => return Err("unterminated .npy header dictionary".to_string()),
                _ => {}
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(':')?;
            self.skip_whitespace();
            let value = self.parse_value(1)?;
            if dict.insert(key.clone(), value).is_some() {
                return Err(format!("duplicate key '{key}' in .npy header"));
            }
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                Some(ch) => {
                    return Err(format!(
                        "unexpected character '{ch}' after value in .npy header"
                    ));
                }
                None => return Err("unterminated .npy header dictionary".to_string()),
            }
        }
        self.skip_whitespace();
        if self.pos != self.chars.len() {
            return Err("trailing data after .npy header dictionary".to_string());
        }
        Ok(dict)
    }

    fn parse_value(&mut self, depth: usize) -> Result<HeaderValue, String> {
        if depth > MAX_HEADER_DEPTH {
            return Err("nested value in .npy header is too deep".to_string());
        }
        self.skip_whitespace();
        match self.peek() {
            Some('\'') | Some('"') => Ok(HeaderValue::Str(self.parse_string()?)),
            Some('(') => self.parse_sequence('(', ')', depth, true),
            Some('[') => self.parse_sequence('[', ']', depth, false),
            Some(ch) if ch.is_ascii_digit() || ch == '+' || ch == '-' => self.parse_int(),
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => self.parse_identifier(),
            Some(ch) => Err(format!("unexpected character '{ch}' in .npy header value")),
            None => Err("unexpected end of .npy header while parsing value".to_string()),
        }
    }

    fn parse_sequence(
        &mut self,
        open: char,
        close: char,
        depth: usize,
        is_tuple: bool,
    ) -> Result<HeaderValue, String> {
        self.expect(open)?;
        let mut items = Vec::new();
        loop {
            self.skip_whitespace();
            if self.peek() == Some(close) {
                self.pos += 1;
                break;
            }
            if self.peek().is_none() {
                return Err(format!(
                    "unterminated sequence in .npy header, expected '{close}'"
                ));
            }
            items.push(self.parse_value(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(ch) if ch == close => {
                    self.pos += 1;
                    break;
                }
                Some(ch) => {
                    return Err(format!(
                        "expected ',' or '{close}' in .npy header, found '{ch}'"
                    ));
                }
                None => {
                    return Err(format!(
                        "unterminated sequence in .npy header, expected '{close}'"
                    ));
                }
            }
        }
        if is_tuple {
            Ok(HeaderValue::Tuple(items))
        } else {
            Ok(HeaderValue::List(items))
        }
    }

    fn parse_identifier(&mut self) -> Result<HeaderValue, String> {
        let start = self.pos;
        while matches!(self.peek(), Some(ch) if ch.is_ascii_alphanumeric() || ch == '_') {
            self.pos += 1;
        }
        let ident: String = self.chars[start..self.pos].iter().collect();
        match ident.as_str() {
            "True" => Ok(HeaderValue::Bool(true)),
            "False" => Ok(HeaderValue::Bool(false)),
            _ => Err(format!("unsupported identifier '{ident}' in .npy header")),
        }
    }

    fn parse_int(&mut self) -> Result<HeaderValue, String> {
        let mut negative = false;
        match self.peek() {
            Some('-') => {
                negative = true;
                self.pos += 1;
            }
            Some('+') => {
                self.pos += 1;
            }
            _ => {}
        }
        let mut digits = 0usize;
        let mut value: i128 = 0;
        while let Some(ch) = self.peek() {
            let Some(digit) = ch.to_digit(10) else {
                break;
            };
            self.pos += 1;
            digits += 1;
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(i128::from(digit)))
                .ok_or_else(|| "integer in .npy header overflows".to_string())?;
        }
        if digits == 0 {
            return Err("malformed integer in .npy header".to_string());
        }
        Ok(HeaderValue::Int(if negative { -value } else { value }))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self
            .bump()
            .ok_or_else(|| "unexpected end of .npy header while parsing string".to_string())?;
        if quote != '\'' && quote != '"' {
            return Err(format!(
                "expected quoted string in .npy header, found '{quote}'"
            ));
        }
        let mut out = String::new();
        loop {
            let ch = self
                .bump()
                .ok_or_else(|| "unterminated string in .npy header".to_string())?;
            if ch == quote {
                return Ok(out);
            }
            match ch {
                '\n' | '\r' => {
                    return Err("unescaped newline in .npy header string".to_string());
                }
                '\\' => {
                    let escaped = self
                        .bump()
                        .ok_or_else(|| "unterminated escape in .npy header string".to_string())?;
                    let decoded = match escaped {
                        '\\' => '\\',
                        '\'' => '\'',
                        '"' => '"',
                        'a' => '\x07',
                        'b' => '\x08',
                        'f' => '\x0c',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'v' => '\x0b',
                        'x' => self.parse_unicode_escape(2)?,
                        'u' => self.parse_unicode_escape(4)?,
                        'U' => self.parse_unicode_escape(8)?,
                        digit @ '0'..='7' => {
                            let mut code = digit.to_digit(8).unwrap_or(0);
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(next @ '0'..='7') => {
                                        self.pos += 1;
                                        code = code * 8 + next.to_digit(8).unwrap_or(0);
                                    }
                                    _ => break,
                                }
                            }
                            char::from_u32(code)
                                .ok_or_else(|| "invalid octal escape in .npy header".to_string())?
                        }
                        other => {
                            return Err(format!(
                                "unsupported escape '\\{other}' in .npy header string"
                            ));
                        }
                    };
                    out.push(decoded);
                }
                other => out.push(other),
            }
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char, String> {
        let mut code: u32 = 0;
        for _ in 0..digits {
            let ch = self
                .bump()
                .ok_or_else(|| "truncated escape sequence in .npy header string".to_string())?;
            let value = ch
                .to_digit(16)
                .ok_or_else(|| "invalid hexadecimal escape in .npy header string".to_string())?;
            code = code
                .checked_mul(16)
                .and_then(|v| v.checked_add(value))
                .ok_or_else(|| "escape code overflow in .npy header".to_string())?;
        }
        char::from_u32(code)
            .ok_or_else(|| "invalid Unicode scalar in .npy header string escape".to_string())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/numpy.rs"]
mod tests;
