//! Bounded parser for Redis RDB snapshot files.
//!
//! Supports header validation, auxiliary fields, module auxiliary records,
//! SELECTDB/RESIZEDB, expiry/idle/frequency/key attributes, common value types
//! (string with integer/LZF encodings, list, set, zset/zset2, hash, hash with
//! field expiration, quicklist/quicklist2, streams) and summarises compact
//! encodings (listpack, ziplist, intset, zipmap) by digest without decoding
//! every encoded element. Unknown value types fail safely so the engine can
//! fall back to a binary comparison.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const MAX_STRING_BYTES: usize = 32 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 1024 * 1024;
const MAX_KEYS: usize = 200_000;
const MAX_COLLECTION_ELEMENTS: usize = 200_000;
const MAX_AUX_FIELDS: usize = 4096;
const MAX_MODULE_RECORDS: usize = 1024;
const MAX_MODULE_OPCODES: usize = 200_000;
const MAX_STREAM_LISTPACKS: usize = 200_000;
const MAX_STREAM_GROUPS: usize = 100_000;
const MAX_STREAM_PEL: usize = 1_000_000;
const MAX_DATABASES: usize = 1024;
const MAX_PREVIEW_ITEMS: usize = 32;
const MAX_PREVIEW_CHARS: usize = 96;

/// Detection helper: `REDIS` followed by four ASCII version digits.
pub(crate) fn is_redis_rdb_header(bytes: &[u8]) -> bool {
    bytes.len() >= 9 && bytes.starts_with(b"REDIS") && bytes[5..9].iter().all(u8::is_ascii_digit)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

struct StrBytes {
    bytes: Vec<u8>,
    encoding: &'static str,
}

fn is_readable_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(text)
}

fn bytes_summary(bytes: &[u8]) -> Value {
    let digest = sha256_hex(bytes);
    let (preview, encoding, truncated) = match is_readable_text(bytes) {
        Some(text) => {
            let mut preview = String::new();
            let mut truncated = false;
            for (index, ch) in text.chars().enumerate() {
                if index >= MAX_PREVIEW_CHARS {
                    truncated = true;
                    break;
                }
                preview.push(ch);
            }
            (preview, "utf8", truncated)
        }
        None => {
            let limit = MAX_PREVIEW_CHARS / 2;
            let truncated = bytes.len() > limit;
            (
                hex_lower(&bytes[..bytes.len().min(limit)]),
                "hex",
                truncated,
            )
        }
    };
    json!({
        "bytes": bytes.len() as u64,
        "sha256": digest,
        "preview": preview,
        "preview_encoding": encoding,
        "truncated": truncated,
    })
}

fn display_or_summary(bytes: &[u8]) -> Value {
    if let Some(text) = is_readable_text(bytes)
        && text.len() <= 4096
    {
        return Value::String(text.to_string());
    }
    bytes_summary(bytes)
}

fn type_name(rdb_type: u8) -> &'static str {
    match rdb_type {
        0 => "string",
        1 => "list",
        2 => "set",
        3 => "zset",
        4 => "hash",
        5 => "zset2",
        6 => "module_pre_ga",
        7 => "module",
        9 => "hash_zipmap",
        10 => "list_ziplist",
        11 => "set_intset",
        12 => "zset_ziplist",
        13 => "hash_ziplist",
        14 => "list_quicklist",
        15 => "stream_listpacks",
        16 => "hash_listpack",
        17 => "zset_listpack",
        18 => "list_quicklist2",
        19 => "stream_listpacks2",
        20 => "set_listpack",
        21 => "stream_listpacks3",
        22 => "hash_metadata_pre_ga",
        23 => "hash_listpack_ex_pre_ga",
        24 => "hash_metadata",
        25 => "hash_listpack_ex",
        26 => "stream_listpacks4",
        27 => "stream_listpacks5",
        28 => "array",
        29 => "hash_tmpl_lp",
        30 => "hash_tmpl_lp_ref",
        31 => "hash_tmpl_array",
        32 => "hash_tmpl_array_ref",
        33 => "bitmap",
        34 => "set_listpack_ex",
        35 => "set_metadata",
        36 => "gcra",
        _ => "unknown",
    }
}

fn is_object_type(rdb_type: u8) -> bool {
    rdb_type <= 7 || (9..=35).contains(&rdb_type) || rdb_type == 36
}

fn is_stream_type(rdb_type: u8) -> bool {
    matches!(rdb_type, 15 | 19 | 21 | 26 | 27)
}

fn type_option_count(cap: usize, count: u64, what: &str) -> Result<usize, String> {
    let count_usize = usize::try_from(count)
        .map_err(|_| format!("Redis RDB: {what} count exceeds address space"))?;
    if count_usize > cap {
        return Err(format!(
            "Redis RDB: {what} count {count_usize} exceeds limit {cap}"
        ));
    }
    Ok(count_usize)
}

fn digest_parts(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hex_lower(&hasher.finalize())
}

struct Rdb<'a> {
    data: &'a [u8],
    pos: usize,
    keys_parsed: usize,
}

impl<'a> Rdb<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "Redis RDB: offset overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "Redis RDB: unexpected end of file".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_i64_le(&mut self) -> Result<i64, String> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_f64_le(&mut self) -> Result<f64, String> {
        let bytes = self.read_bytes(8)?;
        Ok(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_len_raw(&mut self) -> Result<(u64, bool), String> {
        let first = self.read_u8()?;
        match first >> 6 {
            0 => Ok((u64::from(first & 0x3f), false)),
            1 => {
                let second = self.read_u8()?;
                Ok(((u64::from(first & 0x3f) << 8) | u64::from(second), false))
            }
            2 => {
                if first == 0x80 {
                    let bytes = self.read_bytes(4)?;
                    Ok((
                        u64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
                        false,
                    ))
                } else if first == 0x81 {
                    let bytes = self.read_bytes(8)?;
                    Ok((
                        u64::from_be_bytes([
                            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6],
                            bytes[7],
                        ]),
                        false,
                    ))
                } else {
                    Err(format!(
                        "Redis RDB: invalid length encoding byte 0x{first:02x}"
                    ))
                }
            }
            _ => Ok((u64::from(first & 0x3f), true)),
        }
    }

    fn read_len(&mut self) -> Result<u64, String> {
        let (value, encoded) = self.read_len_raw()?;
        if encoded {
            return Err("Redis RDB: encoded value where a length was expected".to_string());
        }
        Ok(value)
    }

    fn read_count(&mut self, cap: usize, what: &str) -> Result<usize, String> {
        let value = self.read_len()?;
        type_option_count(cap, value, what)
    }

    fn read_i64_bytes_encoding(&mut self, kind: u64) -> Result<Vec<u8>, String> {
        match kind {
            0 => {
                let value = self.read_u8()? as i8;
                Ok(value.to_string().into_bytes())
            }
            1 => {
                let bytes = self.read_bytes(2)?;
                let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                Ok(value.to_string().into_bytes())
            }
            2 => {
                let bytes = self.read_bytes(4)?;
                let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                Ok(value.to_string().into_bytes())
            }
            _ => Err(format!("Redis RDB: unknown integer encoding {kind}")),
        }
    }

    fn read_lzf(&mut self) -> Result<Vec<u8>, String> {
        let compressed_len = self.read_len()?;
        let uncompressed_len = self.read_len()?;
        let compressed_len = usize::try_from(compressed_len)
            .map_err(|_| "Redis RDB: compressed length exceeds address space".to_string())?;
        let uncompressed_len = usize::try_from(uncompressed_len)
            .map_err(|_| "Redis RDB: uncompressed length exceeds address space".to_string())?;
        if uncompressed_len > MAX_STRING_BYTES {
            return Err(format!(
                "Redis RDB: LZF string length {uncompressed_len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        if compressed_len > MAX_STRING_BYTES {
            return Err(format!(
                "Redis RDB: LZF compressed length {compressed_len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        let compressed = self.read_bytes(compressed_len)?;
        lzf_decompress(compressed, uncompressed_len)
    }

    fn read_string_bytes(&mut self, cap: usize) -> Result<StrBytes, String> {
        let (value, encoded) = self.read_len_raw()?;
        if encoded {
            match value {
                0..=2 => Ok(StrBytes {
                    bytes: self.read_i64_bytes_encoding(value)?,
                    encoding: match value {
                        0 => "int8",
                        1 => "int16",
                        _ => "int32",
                    },
                }),
                3 => Ok(StrBytes {
                    bytes: self.read_lzf()?,
                    encoding: "lzf",
                }),
                other => Err(format!("Redis RDB: unknown string encoding {other}")),
            }
        } else {
            let len = usize::try_from(value)
                .map_err(|_| "Redis RDB: string length exceeds address space".to_string())?;
            if len > cap || len > MAX_STRING_BYTES {
                return Err(format!(
                    "Redis RDB: string length {len} exceeds limit {cap}"
                ));
            }
            if len > self.remaining() {
                return Err("Redis RDB: truncated string value".to_string());
            }
            let bytes = self.read_bytes(len)?.to_vec();
            Ok(StrBytes {
                bytes,
                encoding: "raw",
            })
        }
    }

    fn read_string(&mut self) -> Result<StrBytes, String> {
        self.read_string_bytes(MAX_STRING_BYTES)
    }

    fn skip_module_stream(&mut self) -> Result<Value, String> {
        let start = self.pos;
        let mut opcodes = 0usize;
        loop {
            let (opcode, encoded) = self.read_len_raw()?;
            if encoded {
                return Err("Redis RDB: encoded module opcode".to_string());
            }
            if opcode == 0 {
                break;
            }
            opcodes = opcodes
                .checked_add(1)
                .ok_or_else(|| "Redis RDB: module opcode count overflow".to_string())?;
            if opcodes > MAX_MODULE_OPCODES {
                return Err(format!(
                    "Redis RDB: module opcode count exceeds limit {MAX_MODULE_OPCODES}"
                ));
            }
            match opcode {
                1 | 2 => {
                    let _ = self.read_len_raw()?;
                }
                3 => {
                    self.read_bytes(4)?;
                }
                4 => {
                    self.read_bytes(8)?;
                }
                5 => {
                    self.read_string()?;
                }
                other => {
                    return Err(format!("Redis RDB: unsupported module opcode {other}"));
                }
            }
        }
        let payload = &self.data[start..self.pos];
        Ok(json!({
            "opcodes": opcodes,
            "bytes": payload.len() as u64,
            "sha256": sha256_hex(payload),
        }))
    }
}

fn lzf_decompress(input: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    let mut output = Vec::with_capacity(expected_len.min(1024 * 1024));
    let mut pos = 0usize;
    while pos < input.len() {
        let control = input[pos];
        pos += 1;
        if control < 32 {
            let len = usize::from(control) + 1;
            let end = pos
                .checked_add(len)
                .ok_or_else(|| "Redis RDB: LZF literal overflow".to_string())?;
            if end > input.len() {
                return Err("Redis RDB: truncated LZF literal run".to_string());
            }
            if output.len().saturating_add(len) > expected_len {
                return Err("Redis RDB: LZF output exceeds declared length".to_string());
            }
            output.extend_from_slice(&input[pos..end]);
            pos = end;
        } else {
            let mut len = usize::from(control >> 5);
            let mut reference = output.len();
            let high = usize::from(control & 0x1f) << 8;
            let back = high
                .checked_add(1)
                .ok_or_else(|| "Redis RDB: LZF back-reference overflow".to_string())?;
            reference = reference
                .checked_sub(back)
                .ok_or_else(|| "Redis RDB: invalid LZF back-reference".to_string())?;
            if len == 7 {
                let extra = *input
                    .get(pos)
                    .ok_or_else(|| "Redis RDB: truncated LZF length".to_string())?;
                pos += 1;
                len += usize::from(extra);
            }
            let low = *input
                .get(pos)
                .ok_or_else(|| "Redis RDB: truncated LZF offset".to_string())?;
            pos += 1;
            let low = usize::from(low);
            reference = reference
                .checked_sub(low)
                .ok_or_else(|| "Redis RDB: invalid LZF back-reference".to_string())?;
            len = len
                .checked_add(2)
                .ok_or_else(|| "Redis RDB: LZF length overflow".to_string())?;
            if output.len().saturating_add(len) > expected_len {
                return Err("Redis RDB: LZF output exceeds declared length".to_string());
            }
            for offset in 0..len {
                let byte = *output
                    .get(reference + offset)
                    .ok_or_else(|| "Redis RDB: LZF back-reference out of range".to_string())?;
                output.push(byte);
            }
        }
    }
    if output.len() != expected_len {
        return Err(format!(
            "Redis RDB: LZF decompressed length {} != expected {expected_len}",
            output.len()
        ));
    }
    Ok(output)
}

struct KeyRecord {
    key: Vec<u8>,
    value: Value,
}

#[derive(Default)]
struct DbAccumulator {
    resizedb: Option<Value>,
    keys: Vec<KeyRecord>,
    type_counts: BTreeMap<String, usize>,
    expires: usize,
}

struct ParsedRdb {
    databases: BTreeMap<u64, DbAccumulator>,
    aux_fields: Vec<Value>,
    module_aux: Vec<Value>,
    functions: Vec<Value>,
    slot_info: Vec<Value>,
    hash_templates: Vec<Value>,
    total_keys: usize,
    type_counts: BTreeMap<String, usize>,
}

impl ParsedRdb {
    fn new() -> Self {
        Self {
            databases: BTreeMap::new(),
            aux_fields: Vec::new(),
            module_aux: Vec::new(),
            functions: Vec::new(),
            slot_info: Vec::new(),
            hash_templates: Vec::new(),
            total_keys: 0,
            type_counts: BTreeMap::new(),
        }
    }
}

fn parse_list_elements(rdb: &mut Rdb<'_>, count: usize) -> Result<(Vec<Vec<u8>>, Value), String> {
    let mut elements: Vec<Vec<u8>> = Vec::new();
    let mut preview = Vec::new();
    for index in 0..count {
        let item = rdb.read_string()?;
        if index < MAX_PREVIEW_ITEMS {
            preview.push(bytes_summary(&item.bytes));
        }
        elements.push(item.bytes);
    }
    let refs: Vec<&[u8]> = elements.iter().map(Vec::as_slice).collect();
    let digest = digest_parts(&refs);
    Ok((
        elements,
        json!({
            "count": count,
            "items_preview": preview,
            "items_truncated": count > MAX_PREVIEW_ITEMS,
            "digest": digest,
        }),
    ))
}

fn parse_string_value(rdb: &mut Rdb<'_>) -> Result<Value, String> {
    let value = rdb.read_string()?;
    Ok(json!({
        "encoding": value.encoding,
        "value": bytes_summary(&value.bytes),
    }))
}

fn parse_list_rdb(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    match rdb_type {
        1 => {
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "list")?;
            let (_, summary) = parse_list_elements(rdb, count)?;
            Ok(summary)
        }
        10 => {
            let blob = rdb.read_string()?;
            Ok(compact_blob_summary(rdb_type, &blob.bytes))
        }
        14 | 18 => {
            let nodes = rdb.read_count(MAX_COLLECTION_ELEMENTS, "quicklist")?;
            let mut node_digests = Vec::new();
            let mut preview = Vec::new();
            let mut total_bytes = 0u64;
            for index in 0..nodes {
                let container = if rdb_type == 18 {
                    let value = rdb.read_len()?;
                    if value != 1 && value != 2 {
                        return Err(format!("Redis RDB: invalid quicklist container {value}"));
                    }
                    value
                } else {
                    1
                };
                let blob = rdb.read_string()?;
                total_bytes = total_bytes.saturating_add(blob.bytes.len() as u64);
                node_digests.push(sha256_hex(&blob.bytes));
                if index < MAX_PREVIEW_ITEMS {
                    preview.push(json!({
                        "container": if container == 2 { "plain" } else { "packed" },
                        "bytes": blob.bytes.len() as u64,
                        "sha256": sha256_hex(&blob.bytes),
                    }));
                }
            }
            let digest_material = node_digests.join("");
            Ok(json!({
                "count": nodes,
                "nodes_preview": preview,
                "nodes_truncated": nodes > MAX_PREVIEW_ITEMS,
                "bytes": total_bytes,
                "digest": sha256_hex(digest_material.as_bytes()),
            }))
        }
        _ => Err("Redis RDB: internal list type mismatch".to_string()),
    }
}

fn compact_blob_summary(rdb_type: u8, blob: &[u8]) -> Value {
    let mut object = Map::new();
    object.insert(
        "encoding".to_string(),
        Value::String(
            match rdb_type {
                9 => "zipmap",
                10 => "ziplist",
                11 => "intset",
                12 => "ziplist",
                13 => "ziplist",
                16 => "listpack",
                17 => "listpack",
                20 => "listpack",
                23 => "listpack_ex",
                25 => "listpack_ex",
                34 => "listpack_ex",
                _ => "compact",
            }
            .to_string(),
        ),
    );
    object.insert("bytes".to_string(), Value::from(blob.len() as u64));
    object.insert("sha256".to_string(), Value::String(sha256_hex(blob)));
    if rdb_type == 11 && blob.len() >= 8 {
        let encoding = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
        let count = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]);
        let valid = matches!(encoding, 2 | 4 | 8)
            && 8u64.checked_add(u64::from(count).saturating_mul(u64::from(encoding)))
                == Some(blob.len() as u64);
        object.insert("intset_encoding_bits".to_string(), Value::from(encoding));
        object.insert("intset_count".to_string(), Value::from(count));
        object.insert("intset_valid".to_string(), Value::Bool(valid));
    }
    Value::Object(object)
}

fn parse_set_rdb(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    match rdb_type {
        2 => {
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "set")?;
            let mut members: Vec<Vec<u8>> = Vec::new();
            for _ in 0..count {
                members.push(rdb.read_string()?.bytes);
            }
            members.sort();
            let refs: Vec<&[u8]> = members.iter().map(Vec::as_slice).collect();
            let preview: Vec<Value> = members
                .iter()
                .take(MAX_PREVIEW_ITEMS)
                .map(|item| bytes_summary(item))
                .collect();
            Ok(json!({
                "count": count,
                "members_preview": preview,
                "members_truncated": count > MAX_PREVIEW_ITEMS,
                "digest": digest_parts(&refs),
            }))
        }
        11 | 20 | 34 => {
            let min_expire = if rdb_type == 34 {
                Some(rdb.read_i64_le()?)
            } else {
                None
            };
            let blob = rdb.read_string()?;
            let mut summary = compact_blob_summary(rdb_type, &blob.bytes);
            if let Some(expire) = min_expire
                && let Some(object) = summary.as_object_mut()
            {
                object.insert("min_expire_ms".to_string(), Value::from(expire));
            }
            Ok(summary)
        }
        35 => {
            let min_expire = rdb.read_i64_le()?;
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "set metadata")?;
            let mut members: Vec<(u64, Vec<u8>)> = Vec::new();
            for _ in 0..count {
                let ttl = rdb.read_len()?;
                let member = rdb.read_string()?;
                members.push((ttl, member.bytes));
            }
            members.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)));
            let mut part_refs: Vec<Vec<u8>> = Vec::new();
            for (ttl, member) in &members {
                let mut meta = ttl.to_le_bytes().to_vec();
                meta.extend_from_slice(member);
                part_refs.push(meta);
            }
            let refs: Vec<&[u8]> = part_refs.iter().map(Vec::as_slice).collect();
            let preview: Vec<Value> = members
                .iter()
                .take(MAX_PREVIEW_ITEMS)
                .map(|(ttl, member)| json!({"ttl": ttl, "member": bytes_summary(member)}))
                .collect();
            Ok(json!({
                "min_expire_ms": min_expire,
                "count": count,
                "members_preview": preview,
                "members_truncated": count > MAX_PREVIEW_ITEMS,
                "digest": digest_parts(&refs),
            }))
        }
        _ => Err("Redis RDB: internal set type mismatch".to_string()),
    }
}

fn format_score(score: f64) -> String {
    if score.is_nan() {
        "nan".to_string()
    } else if score.is_infinite() {
        if score.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        }
    } else {
        format!("{score}")
    }
}

fn parse_old_double(rdb: &mut Rdb<'_>) -> Result<f64, String> {
    let len = rdb.read_u8()?;
    match len {
        253 => Ok(f64::NAN),
        254 => Ok(f64::INFINITY),
        255 => Ok(f64::NEG_INFINITY),
        other => {
            let bytes = rdb.read_bytes(usize::from(other))?;
            let text = std::str::from_utf8(bytes)
                .map_err(|_| "Redis RDB: invalid zset double string".to_string())?;
            text.parse::<f64>()
                .map_err(|_| format!("Redis RDB: invalid zset double '{text}'"))
        }
    }
}

fn parse_zset_rdb(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    match rdb_type {
        3 | 5 => {
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "zset")?;
            let mut entries: Vec<(Vec<u8>, String)> = Vec::new();
            for _ in 0..count {
                let member = rdb.read_string()?;
                let score = if rdb_type == 5 {
                    rdb.read_f64_le()?
                } else {
                    parse_old_double(rdb)?
                };
                if score.is_nan() {
                    return Err("Redis RDB: NaN zset score".to_string());
                }
                entries.push((member.bytes, format_score(score)));
            }
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            let mut part_refs: Vec<Vec<u8>> = Vec::new();
            for (member, score) in &entries {
                let mut part = member.clone();
                part.push(0);
                part.extend_from_slice(score.as_bytes());
                part_refs.push(part);
            }
            let refs: Vec<&[u8]> = part_refs.iter().map(Vec::as_slice).collect();
            let preview: Vec<Value> = entries
                .iter()
                .take(MAX_PREVIEW_ITEMS)
                .map(|(member, score)| json!({"member": bytes_summary(member), "score": score}))
                .collect();
            Ok(json!({
                "count": count,
                "members_preview": preview,
                "members_truncated": count > MAX_PREVIEW_ITEMS,
                "digest": digest_parts(&refs),
            }))
        }
        12 | 17 => {
            let blob = rdb.read_string()?;
            Ok(compact_blob_summary(rdb_type, &blob.bytes))
        }
        _ => Err("Redis RDB: internal zset type mismatch".to_string()),
    }
}

fn parse_hash_rdb(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    match rdb_type {
        4 => {
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "hash")?;
            let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
            for _ in 0..count {
                let field = rdb.read_string()?;
                let value = rdb.read_string()?;
                entries.push((field.bytes, value.bytes));
            }
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            let preview: Vec<Value> = entries
                .iter()
                .take(MAX_PREVIEW_ITEMS)
                .map(|(field, value)| {
                    json!({"field": bytes_summary(field), "value": bytes_summary(value)})
                })
                .collect();
            let mut part_refs = Vec::new();
            for (field, value) in &entries {
                let mut part = field.clone();
                part.push(0);
                part.extend_from_slice(value);
                part_refs.push(part);
            }
            let refs: Vec<&[u8]> = part_refs.iter().map(Vec::as_slice).collect();
            Ok(json!({
                "count": count,
                "entries_preview": preview,
                "entries_truncated": count > MAX_PREVIEW_ITEMS,
                "digest": digest_parts(&refs),
            }))
        }
        22 | 24 => {
            let min_expire = if rdb_type == 24 {
                Some(rdb.read_i64_le()?)
            } else {
                None
            };
            let count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "hash metadata")?;
            let mut entries: Vec<(Vec<u8>, Vec<u8>, u64)> = Vec::new();
            for _ in 0..count {
                let ttl = rdb.read_len()?;
                let field = rdb.read_string()?;
                let value = rdb.read_string()?;
                entries.push((field.bytes, value.bytes, ttl));
            }
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            let mut part_refs = Vec::new();
            for (field, value, ttl) in &entries {
                let mut part = ttl.to_le_bytes().to_vec();
                part.extend_from_slice(field);
                part.push(0);
                part.extend_from_slice(value);
                part_refs.push(part);
            }
            let refs: Vec<&[u8]> = part_refs.iter().map(Vec::as_slice).collect();
            let preview: Vec<Value> = entries
                .iter()
                .take(MAX_PREVIEW_ITEMS)
                .map(|(field, value, ttl)| {
                    json!({
                        "field": bytes_summary(field),
                        "value": bytes_summary(value),
                        "ttl": ttl,
                    })
                })
                .collect();
            let mut object = Map::new();
            if let Some(expire) = min_expire {
                object.insert("min_expire_ms".to_string(), Value::from(expire));
            }
            object.insert("count".to_string(), Value::from(count as u64));
            object.insert("entries_preview".to_string(), Value::Array(preview));
            object.insert(
                "entries_truncated".to_string(),
                Value::Bool(count > MAX_PREVIEW_ITEMS),
            );
            object.insert("digest".to_string(), Value::String(digest_parts(&refs)));
            Ok(Value::Object(object))
        }
        9 | 13 | 16 | 23 | 25 => {
            let min_expire = if rdb_type == 25 {
                Some(rdb.read_i64_le()?)
            } else {
                None
            };
            let blob = rdb.read_string()?;
            let mut summary = compact_blob_summary(rdb_type, &blob.bytes);
            if let Some(expire) = min_expire
                && let Some(object) = summary.as_object_mut()
            {
                object.insert("min_expire_ms".to_string(), Value::from(expire));
            }
            Ok(summary)
        }
        _ => Err("Redis RDB: internal hash type mismatch".to_string()),
    }
}

fn parse_stream_id(rdb: &mut Rdb<'_>) -> Result<(u64, u64), String> {
    let ms = rdb.read_len()?;
    let seq = rdb.read_len()?;
    Ok((ms, seq))
}

fn parse_stream_rdb(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    if !is_stream_type(rdb_type) {
        return Err("Redis RDB: internal stream type mismatch".to_string());
    }
    let listpack_count = rdb.read_count(MAX_STREAM_LISTPACKS, "stream listpack")?;
    let mut digest_hasher = Sha256::new();
    let mut listpack_bytes = 0u64;
    for _ in 0..listpack_count {
        let node_key = rdb.read_string()?;
        let blob = rdb.read_string()?;
        if node_key.bytes.len() != 16 {
            return Err("Redis RDB: stream node key is not 16 bytes".to_string());
        }
        listpack_bytes = listpack_bytes.saturating_add(blob.bytes.len() as u64);
        digest_hasher.update((blob.bytes.len() as u64).to_le_bytes());
        digest_hasher.update(&blob.bytes);
    }
    let length = rdb.read_len()?;
    let last_ms = rdb.read_len()?;
    let last_seq = rdb.read_len()?;
    let (first_ms, first_seq, max_deleted_ms, max_deleted_seq, entries_added) = if rdb_type >= 19 {
        let (first_ms, first_seq) = parse_stream_id(rdb)?;
        let (max_deleted_ms, max_deleted_seq) = parse_stream_id(rdb)?;
        let entries_added = rdb.read_len()?;
        (
            Some(first_ms),
            Some(first_seq),
            Some(max_deleted_ms),
            Some(max_deleted_seq),
            entries_added,
        )
    } else {
        (None, None, None, None, length)
    };
    let cgroup_count = rdb.read_count(MAX_STREAM_GROUPS, "stream consumer group")?;
    let mut group_names = Vec::new();
    let mut consumers_total = 0usize;
    for _ in 0..cgroup_count {
        let name = rdb.read_string()?;
        if group_names.len() < MAX_PREVIEW_ITEMS {
            group_names.push(display_or_summary(&name.bytes));
        }
        let _cg_id = parse_stream_id(rdb)?;
        if rdb_type >= 19 {
            let _cg_offset = rdb.read_len()?;
        }
        let pel_size = rdb.read_count(MAX_STREAM_PEL, "stream PEL")?;
        for _ in 0..pel_size {
            rdb.read_bytes(16)?;
            let _delivery_time = rdb.read_i64_le()?;
            let _delivery_count = rdb.read_len()?;
        }
        let consumers = rdb.read_count(MAX_STREAM_PEL, "stream consumers")?;
        consumers_total = consumers_total.saturating_add(consumers);
        for _ in 0..consumers {
            let _consumer_name = rdb.read_string()?;
            let _seen_time = rdb.read_i64_le()?;
            if rdb_type >= 21 {
                let _active_time = rdb.read_i64_le()?;
            }
            let consumer_pel = rdb.read_count(MAX_STREAM_PEL, "stream consumer PEL")?;
            for _ in 0..consumer_pel {
                rdb.read_bytes(16)?;
            }
        }
        if rdb_type >= 27 {
            let nacked = rdb.read_count(MAX_STREAM_PEL, "stream NACK zone")?;
            for _ in 0..nacked {
                rdb.read_bytes(16)?;
            }
        }
    }
    let mut idmp = None;
    if rdb_type >= 26 {
        let duration = rdb.read_len()?;
        let max_entries = rdb.read_len()?;
        let producers = rdb.read_count(MAX_STREAM_PEL, "stream IDMP producer")?;
        let mut idmp_entries = 0u64;
        for _ in 0..producers {
            let _pid = rdb.read_string()?;
            let count = rdb.read_count(MAX_STREAM_PEL, "stream IDMP entry")?;
            idmp_entries = idmp_entries.saturating_add(count as u64);
            for _ in 0..count {
                let _iid = rdb.read_string()?;
                let _id = parse_stream_id(rdb)?;
            }
        }
        let iids_added = rdb.read_len()?;
        let iids_duplicates = rdb.read_len()?;
        idmp = Some(json!({
            "duration": duration,
            "max_entries": max_entries,
            "producers": producers,
            "entries": idmp_entries,
            "iids_added": iids_added,
            "iids_duplicates": iids_duplicates,
        }));
    }
    let mut object = Map::new();
    object.insert(
        "listpack_count".to_string(),
        Value::from(listpack_count as u64),
    );
    object.insert("listpack_bytes".to_string(), Value::from(listpack_bytes));
    object.insert(
        "listpack_sha256".to_string(),
        Value::String(hex_lower(&digest_hasher.finalize())),
    );
    object.insert("length".to_string(), Value::from(length));
    object.insert(
        "last_id".to_string(),
        json!({"ms": last_ms, "seq": last_seq}),
    );
    if let (Some(ms), Some(seq)) = (first_ms, first_seq) {
        object.insert("first_id".to_string(), json!({"ms": ms, "seq": seq}));
    }
    if let (Some(ms), Some(seq)) = (max_deleted_ms, max_deleted_seq) {
        object.insert(
            "max_deleted_entry_id".to_string(),
            json!({"ms": ms, "seq": seq}),
        );
    }
    object.insert("entries_added".to_string(), Value::from(entries_added));
    object.insert(
        "consumer_groups".to_string(),
        Value::from(cgroup_count as u64),
    );
    object.insert(
        "consumer_group_names".to_string(),
        Value::Array(group_names),
    );
    object.insert("consumers".to_string(), Value::from(consumers_total as u64));
    if let Some(idmp) = idmp {
        object.insert("idmp".to_string(), idmp);
    }
    Ok(Value::Object(object))
}

fn parse_value(rdb: &mut Rdb<'_>, rdb_type: u8) -> Result<Value, String> {
    match rdb_type {
        0 => parse_string_value(rdb),
        1 | 10 | 14 | 18 => parse_list_rdb(rdb, rdb_type),
        2 | 11 | 20 | 34 | 35 => parse_set_rdb(rdb, rdb_type),
        3 | 5 | 12 | 17 => parse_zset_rdb(rdb, rdb_type),
        4 | 9 | 13 | 16 | 22 | 23 | 24 | 25 => parse_hash_rdb(rdb, rdb_type),
        15 | 19 | 21 | 26 | 27 => parse_stream_rdb(rdb, rdb_type),
        7 => {
            let module_id = rdb.read_len()?;
            let summary = rdb.skip_module_stream()?;
            let mut object = Map::new();
            object.insert("module_id".to_string(), Value::from(module_id));
            if let Value::Object(fields) = summary {
                for (key, value) in fields {
                    object.insert(key, value);
                }
            }
            Ok(Value::Object(object))
        }
        6 => Err("Redis RDB: pre-GA module value format is not supported".to_string()),
        other => Err(format!(
            "Redis RDB: unsupported value type {other} ({})",
            type_name(other)
        )),
    }
}

fn parse_key_value(
    rdb: &mut Rdb<'_>,
    rdb_type: u8,
    pending: &mut PendingKey,
    parsed: &mut ParsedRdb,
    current_db: u64,
) -> Result<(), String> {
    if rdb.keys_parsed >= MAX_KEYS {
        return Err(format!("Redis RDB: key count exceeds limit {MAX_KEYS}"));
    }
    if !is_object_type(rdb_type) {
        return Err(format!("Redis RDB: unknown object type {rdb_type}"));
    }
    let key = rdb.read_string_bytes(MAX_KEY_BYTES)?;
    let value = parse_value(rdb, rdb_type)?;
    rdb.keys_parsed += 1;
    parsed.total_keys += 1;
    let label = type_name(rdb_type).to_string();
    *parsed.type_counts.entry(label.clone()).or_default() += 1;
    if !parsed.databases.contains_key(&current_db) && parsed.databases.len() >= MAX_DATABASES {
        return Err(format!(
            "Redis RDB: database count exceeds limit {MAX_DATABASES}"
        ));
    }
    let database = parsed.databases.entry(current_db).or_default();
    *database.type_counts.entry(label.clone()).or_default() += 1;
    let mut entry = Map::new();
    entry.insert("name".to_string(), bytes_summary(&key.bytes));
    entry.insert(
        "type".to_string(),
        Value::String(type_label(rdb_type).to_string()),
    );
    entry.insert("rdb_type".to_string(), Value::from(rdb_type));
    entry.insert(
        "rdb_type_name".to_string(),
        Value::String(type_name(rdb_type).to_string()),
    );
    if let Some(expire) = pending.expire_ms {
        entry.insert("expiry_ms".to_string(), Value::from(expire));
        database.expires += 1;
    }
    if let Some(idle) = pending.idle {
        entry.insert("idle".to_string(), Value::from(idle));
    }
    if let Some(freq) = pending.freq {
        entry.insert("freq".to_string(), Value::from(freq));
    }
    if pending.no_evict {
        entry.insert("no_evict".to_string(), Value::Bool(true));
    }
    entry.insert("value".to_string(), value.clone());
    let mut value_hash = Sha256::new();
    match value {
        Value::Object(ref map) => {
            if let Some(Value::String(digest)) = map.get("digest") {
                value_hash.update(digest.as_bytes());
            } else if let Some(Value::String(digest)) = map.get("sha256") {
                value_hash.update(digest.as_bytes());
            } else if let Some(value) = map.get("value") {
                value_hash.update(value.to_string().as_bytes());
            } else {
                value_hash.update(serde_json::to_string(&value).unwrap_or_default().as_bytes());
            }
        }
        other => value_hash.update(other.to_string().as_bytes()),
    }
    entry.insert(
        "value_digest".to_string(),
        Value::String(hex_lower(&value_hash.finalize())),
    );
    database.keys.push(KeyRecord {
        key: key.bytes,
        value: Value::Object(entry),
    });
    *pending = PendingKey::default();
    Ok(())
}

fn type_label(rdb_type: u8) -> &'static str {
    match rdb_type {
        0 => "string",
        1 | 10 | 14 | 18 => "list",
        2 | 11 | 20 | 34 | 35 => "set",
        3 | 5 | 12 | 17 => "zset",
        4 | 9 | 13 | 16 | 22 | 23 | 24 | 25 => "hash",
        15 | 19 | 21 | 26 | 27 => "stream",
        7 => "module",
        _ => "unknown",
    }
}

#[derive(Default)]
struct PendingKey {
    expire_ms: Option<i64>,
    idle: Option<u64>,
    freq: Option<u8>,
    no_evict: bool,
}

fn parse_hash_template(rdb: &mut Rdb<'_>) -> Result<Value, String> {
    let id = rdb.read_len()?;
    let field_count = rdb.read_count(MAX_COLLECTION_ELEMENTS, "hash template field")?;
    let mut fields = Vec::new();
    let mut part_refs = Vec::new();
    for index in 0..field_count {
        let field = rdb.read_string()?;
        if index < MAX_PREVIEW_ITEMS {
            fields.push(display_or_summary(&field.bytes));
        }
        part_refs.push(field.bytes);
    }
    let refs: Vec<&[u8]> = part_refs.iter().map(Vec::as_slice).collect();
    Ok(json!({
        "id": id,
        "field_count": field_count,
        "fields_preview": fields,
        "fields_truncated": field_count > MAX_PREVIEW_ITEMS,
        "digest": digest_parts(&refs),
    }))
}

/// Parse a Redis RDB file into deterministic JSON metadata.
pub fn parse_redis_rdb(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 9 {
        return Err("Redis RDB: truncated header".to_string());
    }
    if !bytes.starts_with(b"REDIS") {
        return Err("Redis RDB: missing REDIS magic".to_string());
    }
    let version_digits = std::str::from_utf8(&bytes[5..9])
        .map_err(|_| "Redis RDB: invalid version digits".to_string())?;
    if !version_digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Redis RDB: invalid version digits".to_string());
    }
    let version = version_digits
        .parse::<u32>()
        .map_err(|_| "Redis RDB: invalid version number".to_string())?;
    let mut rdb = Rdb {
        data: bytes,
        pos: 9,
        keys_parsed: 0,
    };
    let mut parsed = ParsedRdb::new();
    let mut current_db = 0u64;
    let mut db_order: BTreeSet<u64> = BTreeSet::new();
    db_order.insert(0);
    parsed.databases.entry(0).or_default();
    let mut pending = PendingKey::default();
    loop {
        if rdb.remaining() == 0 {
            return Err("Redis RDB: unexpected end of file before EOF opcode".to_string());
        }
        let opcode = rdb.read_u8()?;
        match opcode {
            255 => {
                break;
            }
            254 => {
                current_db = rdb.read_len()?;
                if db_order.insert(current_db) && db_order.len() > MAX_DATABASES {
                    return Err(format!(
                        "Redis RDB: database count exceeds limit {MAX_DATABASES}"
                    ));
                }
                parsed.databases.entry(current_db).or_default();
            }
            251 => {
                let db_size = rdb.read_len()?;
                let expires_size = rdb.read_len()?;
                parsed.databases.entry(current_db).or_default().resizedb =
                    Some(json!({"db_size": db_size, "expires_size": expires_size}));
            }
            252 => {
                pending.expire_ms = Some(rdb.read_i64_le()?);
            }
            253 => {
                let seconds = rdb.read_bytes(4)?;
                let seconds = i32::from_le_bytes([seconds[0], seconds[1], seconds[2], seconds[3]]);
                pending.expire_ms = Some(i64::from(seconds).saturating_mul(1000));
            }
            248 => {
                pending.idle = Some(rdb.read_len()?);
            }
            249 => {
                pending.freq = Some(rdb.read_u8()?);
            }
            241 => {
                pending.no_evict = true;
            }
            244 => {
                let slot_id = rdb.read_len()?;
                let slot_size = rdb.read_len()?;
                let expires_slot_size = rdb.read_len()?;
                if parsed.slot_info.len() >= MAX_AUX_FIELDS {
                    return Err("Redis RDB: slot info count exceeds limit".to_string());
                }
                parsed.slot_info.push(json!({
                    "slot_id": slot_id,
                    "slot_size": slot_size,
                    "expires_slot_size": expires_slot_size,
                }));
            }
            250 => {
                let key = rdb.read_string()?;
                let value = rdb.read_string()?;
                if parsed.aux_fields.len() >= MAX_AUX_FIELDS {
                    return Err(format!(
                        "Redis RDB: auxiliary field count exceeds limit {MAX_AUX_FIELDS}"
                    ));
                }
                parsed.aux_fields.push(json!({
                    "key": display_or_summary(&key.bytes),
                    "key_summary": bytes_summary(&key.bytes),
                    "value": display_or_summary(&value.bytes),
                    "value_summary": bytes_summary(&value.bytes),
                }));
            }
            247 => {
                if parsed.module_aux.len() >= MAX_MODULE_RECORDS {
                    return Err(format!(
                        "Redis RDB: module aux count exceeds limit {MAX_MODULE_RECORDS}"
                    ));
                }
                let module_id = rdb.read_len()?;
                let when_opcode = rdb.read_len()?;
                if when_opcode != 2 {
                    return Err(format!(
                        "Redis RDB: invalid module aux when opcode {when_opcode}"
                    ));
                }
                let when = rdb.read_len()?;
                let summary = rdb.skip_module_stream()?;
                parsed.module_aux.push(json!({
                    "module_id": module_id,
                    "when": when,
                    "payload": summary,
                }));
            }
            245 => {
                if parsed.functions.len() >= MAX_MODULE_RECORDS {
                    return Err(format!(
                        "Redis RDB: function library count exceeds limit {MAX_MODULE_RECORDS}"
                    ));
                }
                let payload = rdb.read_string()?;
                parsed.functions.push(json!({
                    "bytes": payload.bytes.len() as u64,
                    "sha256": sha256_hex(&payload.bytes),
                    "preview": bytes_summary(&payload.bytes),
                }));
            }
            246 => {
                return Err("Redis RDB: pre-GA function format is not supported".to_string());
            }
            242 => {
                if parsed.hash_templates.len() >= MAX_MODULE_RECORDS {
                    return Err(format!(
                        "Redis RDB: hash template count exceeds limit {MAX_MODULE_RECORDS}"
                    ));
                }
                let template = parse_hash_template(&mut rdb)?;
                parsed.hash_templates.push(template);
            }
            243 => {
                return Err("Redis RDB: key metadata opcode is not supported".to_string());
            }
            other => {
                parse_key_value(&mut rdb, other, &mut pending, &mut parsed, current_db)?;
            }
        }
    }
    let mut checksum = Value::Null;
    let mut trailing_bytes = 0u64;
    if version >= 5 {
        if rdb.remaining() < 8 {
            return Err("Redis RDB: truncated checksum footer".to_string());
        }
        let stored = rdb.read_bytes(8)?;
        let value = u64::from_le_bytes([
            stored[0], stored[1], stored[2], stored[3], stored[4], stored[5], stored[6], stored[7],
        ]);
        checksum = json!({
            "present": true,
            "stored": format!("{value:016x}"),
            "disabled": value == 0,
            "validated": false,
            "note": "CRC64 is recorded but not verified",
        });
        trailing_bytes = rdb.remaining() as u64;
    }
    let mut databases = Map::new();
    for (db_id, database) in parsed.databases {
        let mut keys: Vec<KeyRecord> = database.keys;
        keys.sort_by(|left, right| left.key.cmp(&right.key));
        let key_values: Vec<Value> = keys.into_iter().map(|record| record.value).collect();
        let mut db = Map::new();
        db.insert("id".to_string(), Value::from(db_id));
        if let Some(resizedb) = database.resizedb {
            db.insert("resizedb".to_string(), resizedb);
        }
        db.insert(
            "key_count".to_string(),
            Value::from(key_values.len() as u64),
        );
        db.insert("expires".to_string(), Value::from(database.expires as u64));
        db.insert(
            "type_counts".to_string(),
            Value::Object(
                database
                    .type_counts
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::from(*value as u64)))
                    .collect(),
            ),
        );
        db.insert("keys".to_string(), Value::Array(key_values));
        databases.insert(format!("{db_id}"), Value::Object(db));
    }
    let global_type_counts: Map<String, Value> = parsed
        .type_counts
        .iter()
        .map(|(key, value)| (key.clone(), Value::from(*value as u64)))
        .collect();
    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("redis-rdb".to_string()));
    output.insert(
        "header".to_string(),
        json!({
            "magic": "REDIS",
            "version": version,
            "version_digits": version_digits,
        }),
    );
    output.insert("aux_fields".to_string(), Value::Array(parsed.aux_fields));
    output.insert("module_aux".to_string(), Value::Array(parsed.module_aux));
    output.insert("functions".to_string(), Value::Array(parsed.functions));
    output.insert("slot_info".to_string(), Value::Array(parsed.slot_info));
    output.insert(
        "hash_templates".to_string(),
        Value::Array(parsed.hash_templates),
    );
    output.insert("databases".to_string(), Value::Object(databases));
    output.insert(
        "summary".to_string(),
        json!({
            "databases": db_order.len(),
            "keys": parsed.total_keys,
            "type_counts": Value::Object(global_type_counts),
            "checksum": checksum,
            "trailing_bytes": trailing_bytes,
            "value_digest_note": "keys carry sha256 summaries and canonical value digests",
        }),
    );
    Ok(Value::Object(output))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/redis_rdb.rs"]
mod tests;
