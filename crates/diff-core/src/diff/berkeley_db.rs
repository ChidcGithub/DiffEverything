//! Bounded parser for Berkeley DB (4.x/5.x on-disk layout) btree and hash
//! databases.
//!
//! Scope: modern 512-byte metadata page (magic at offset 12, version, page
//! size, page type, free/last page, key/record counts, btree/hash-specific
//! metadata), btree internal/leaf page traversal with cycle/page/depth caps,
//! hash bucket-page entry extraction, overflow values, and key/value digests.
//! Encrypted databases, legacy 1.85/1.86 headers, duplicate off-page leaves and
//! recno/queue data pages are reported as unsupported (falling back safely).

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write as _;

const BTREE_MAGIC: u32 = 0x0005_3162;
const HASH_MAGIC: u32 = 0x0006_1561;
const QUEUE_MAGIC: u32 = 0x0004_2253;
const P_IBTREE: u8 = 3;
const P_LBTREE: u8 = 5;
const P_OVERFLOW: u8 = 7;
const P_HASHMETA: u8 = 8;
const P_BTREEMETA: u8 = 9;
const P_QAMMETA: u8 = 10;
const P_LDUP: u8 = 12;
const P_HASH_UNSORTED: u8 = 2;
const P_HASH: u8 = 13;
const B_KEYDATA: u8 = 1;
const B_OVERFLOW: u8 = 3;
const B_DELETE: u8 = 0x80;
const H_KEYDATA: u8 = 1;
const H_DUPLICATE: u8 = 2;
const H_OFFPAGE: u8 = 3;
const H_OFFDUP: u8 = 4;
const MAX_PAGE_SIZE: u32 = 65_536;
const MAX_PAGES_VISITED: usize = 100_000;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 32;
const MAX_OVERFLOW_PAGES: usize = 4096;
const MAX_VALUE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREVIEW_CHARS: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn name(self) -> &'static str {
        match self {
            Self::Little => "little",
            Self::Big => "big",
        }
    }
}

fn read_uint(data: &[u8], pos: usize, width: usize, endian: Endian) -> Result<u64, String> {
    if width == 0 || width > 8 {
        return Err(format!("Berkeley DB: invalid integer width {width}"));
    }
    let end = pos
        .checked_add(width)
        .ok_or_else(|| "Berkeley DB: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "Berkeley DB: truncated field".to_string())?;
    let mut value = 0u64;
    match endian {
        Endian::Little => {
            for (index, byte) in bytes.iter().enumerate() {
                value |= u64::from(*byte) << (index * 8);
            }
        }
        Endian::Big => {
            for byte in bytes {
                value = (value << 8) | u64::from(*byte);
            }
        }
    }
    Ok(value)
}

fn read_u16(data: &[u8], pos: usize, endian: Endian) -> Result<u16, String> {
    Ok(read_uint(data, pos, 2, endian)? as u16)
}

fn read_u32(data: &[u8], pos: usize, endian: Endian) -> Result<u32, String> {
    Ok(read_uint(data, pos, 4, endian)? as u32)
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

struct Meta {
    magic: u32,
    magic_name: &'static str,
    version: u32,
    page_size: u32,
    encrypt_alg: u8,
    page_type: u8,
    meta_flags: u8,
    free: u32,
    last_pgno: u32,
    nparts: u32,
    key_count: u32,
    record_count: u32,
    flags: u32,
    uid: String,
    am: Value,
    endian: Endian,
    checksummed: bool,
    page_header_size: usize,
}

fn header_size(checksummed: bool) -> usize {
    if checksummed { 32 } else { 26 }
}

fn detect_endian_version(data: &[u8]) -> Option<(Endian, u32, u32, u32)> {
    for endian in [Endian::Little, Endian::Big] {
        if data.len() < 24 {
            continue;
        }
        let magic = match read_u32(data, 12, endian) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if !matches!(magic, BTREE_MAGIC | HASH_MAGIC | QUEUE_MAGIC) {
            continue;
        }
        let version = match read_u32(data, 16, endian) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let page_size = match read_u32(data, 20, endian) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if version == 0
            || version > 64
            || !(512..=MAX_PAGE_SIZE).contains(&page_size)
            || !page_size.is_power_of_two()
        {
            continue;
        }
        return Some((endian, magic, version, page_size));
    }
    None
}

/// Detection helper: modern Berkeley DB metadata page magic at offset 12.
pub(crate) fn is_berkeley_db_header(bytes: &[u8]) -> bool {
    if bytes.len() < 72 {
        return false;
    }
    let Some((_, magic, _, _)) = detect_endian_version(bytes) else {
        return false;
    };
    let page_type = bytes[25];
    let expected = match magic {
        BTREE_MAGIC => P_BTREEMETA,
        HASH_MAGIC => P_HASHMETA,
        QUEUE_MAGIC => P_QAMMETA,
        _ => return false,
    };
    page_type == expected
}

fn parse_meta(bytes: &[u8]) -> Result<Meta, String> {
    let Some((endian, magic, version, page_size)) = detect_endian_version(bytes) else {
        return Err("Berkeley DB: valid metadata page magic/version not found".to_string());
    };
    if bytes.len() < 512 || bytes.len() < page_size as usize {
        return Err("Berkeley DB: truncated metadata page".to_string());
    }
    let encrypt_alg = bytes[24];
    let page_type = bytes[25];
    let meta_flags = bytes[26];
    let expected_type = match magic {
        BTREE_MAGIC => P_BTREEMETA,
        HASH_MAGIC => P_HASHMETA,
        QUEUE_MAGIC => P_QAMMETA,
        _ => return Err("Berkeley DB: unsupported metadata magic".to_string()),
    };
    if page_type != expected_type {
        return Err(format!(
            "Berkeley DB: metadata page type {page_type} does not match magic"
        ));
    }
    if encrypt_alg != 0 {
        return Err("Berkeley DB: encrypted databases are not supported".to_string());
    }
    let free = read_u32(bytes, 28, endian)?;
    let last_pgno = read_u32(bytes, 32, endian)?;
    let nparts = read_u32(bytes, 36, endian)?;
    let key_count = read_u32(bytes, 40, endian)?;
    let record_count = read_u32(bytes, 44, endian)?;
    let flags = read_u32(bytes, 48, endian)?;
    let uid = hex_lower(&bytes[52..72]);
    let checksummed = meta_flags & 0x01 != 0;
    let page_header_size = header_size(checksummed);
    if page_size as usize <= page_header_size {
        return Err("Berkeley DB: page size is smaller than page header".to_string());
    }
    let am = match magic {
        BTREE_MAGIC => {
            let minkey = read_u32(bytes, 76, endian)?;
            let re_len = read_u32(bytes, 80, endian)?;
            let re_pad = read_u32(bytes, 84, endian)?;
            let root = read_u32(bytes, 88, endian)?;
            json!({
                "kind": "btree",
                "minkey": minkey,
                "re_len": re_len,
                "re_pad": re_pad,
                "root": root,
                "magic_name": "BTREE",
            })
        }
        HASH_MAGIC => {
            let max_bucket = read_u32(bytes, 72, endian)?;
            let high_mask = read_u32(bytes, 76, endian)?;
            let low_mask = read_u32(bytes, 80, endian)?;
            let ffactor = read_u32(bytes, 84, endian)?;
            let nelem = read_u32(bytes, 88, endian)?;
            let h_charkey = read_u32(bytes, 92, endian)?;
            let mut spares = Vec::new();
            for index in 0..32usize {
                spares.push(Value::from(read_u32(bytes, 96 + index * 4, endian)?));
            }
            json!({
                "kind": "hash",
                "max_bucket": max_bucket,
                "high_mask": high_mask,
                "low_mask": low_mask,
                "ffactor": ffactor,
                "nelem": nelem,
                "h_charkey": h_charkey,
                "spares": spares,
                "magic_name": "HASH",
            })
        }
        QUEUE_MAGIC => {
            let first_recno = read_u32(bytes, 72, endian)?;
            let cur_recno = read_u32(bytes, 76, endian)?;
            let re_len = read_u32(bytes, 80, endian)?;
            let re_pad = read_u32(bytes, 84, endian)?;
            let rec_page = read_u32(bytes, 88, endian)?;
            let page_ext = read_u32(bytes, 92, endian)?;
            json!({
                "kind": "queue",
                "first_recno": first_recno,
                "cur_recno": cur_recno,
                "re_len": re_len,
                "re_pad": re_pad,
                "rec_page": rec_page,
                "page_ext": page_ext,
                "magic_name": "QUEUE",
            })
        }
        _ => json!({"kind": "unknown"}),
    };
    Ok(Meta {
        magic,
        magic_name: match magic {
            BTREE_MAGIC => "BTREE",
            HASH_MAGIC => "HASH",
            QUEUE_MAGIC => "QUEUE",
            _ => "UNKNOWN",
        },
        version,
        page_size,
        encrypt_alg,
        page_type,
        meta_flags,
        free,
        last_pgno,
        nparts,
        key_count,
        record_count,
        flags,
        uid,
        am,
        endian,
        checksummed,
        page_header_size,
    })
}

type BytePairs = Vec<(Vec<u8>, Vec<u8>)>;

struct Bdb<'a> {
    data: &'a [u8],
    meta: &'a Meta,
    visited_pages: BTreeSet<u32>,
    pages_visited: usize,
    entries_visited: usize,
    overflow_pages_visited: usize,
}

impl<'a> Bdb<'a> {
    fn page(&self, pgno: u32) -> Result<&'a [u8], String> {
        let offset = u64::from(pgno)
            .checked_mul(u64::from(self.meta.page_size))
            .ok_or_else(|| "Berkeley DB: page offset overflow".to_string())?;
        let offset = usize::try_from(offset)
            .map_err(|_| "Berkeley DB: page offset exceeds address space".to_string())?;
        let page_size = self.meta.page_size as usize;
        let end = offset
            .checked_add(page_size)
            .ok_or_else(|| "Berkeley DB: page range overflow".to_string())?;
        self.data
            .get(offset..end)
            .ok_or_else(|| format!("Berkeley DB: page {pgno} extends past file"))
    }

    fn read_overflow(
        &mut self,
        pgno: u32,
        total_len: u32,
        endian: Endian,
        header_size: usize,
    ) -> Result<Vec<u8>, String> {
        let total_len_usize = usize::try_from(total_len)
            .map_err(|_| "Berkeley DB: overflow length exceeds address space".to_string())?;
        if total_len_usize > MAX_VALUE_BYTES {
            return Err(format!(
                "Berkeley DB: overflow value length {total_len_usize} exceeds limit {MAX_VALUE_BYTES}"
            ));
        }
        let mut output = Vec::with_capacity(total_len_usize.min(1024 * 1024));
        let mut current = pgno;
        let mut remaining = total_len_usize;
        let mut visited = BTreeSet::new();
        while remaining > 0 {
            if current == 0 {
                return Err("Berkeley DB: overflow page chain ended early".to_string());
            }
            if !visited.insert(current) {
                return Err("Berkeley DB: overflow page cycle detected".to_string());
            }
            if visited.len() > MAX_OVERFLOW_PAGES {
                return Err(format!(
                    "Berkeley DB: overflow page count exceeds limit {MAX_OVERFLOW_PAGES}"
                ));
            }
            self.overflow_pages_visited += 1;
            let page = self.page(current)?;
            let page_pgno = read_u32(page, 8, endian)?;
            let next = read_u32(page, 16, endian)?;
            let ov_len = read_u16(page, 22, endian)? as usize;
            let page_type = page[25];
            if page_pgno != current || page_type != P_OVERFLOW {
                return Err(format!(
                    "Berkeley DB: page {current} is not an overflow page"
                ));
            }
            if header_size + ov_len > page.len() {
                return Err(format!(
                    "Berkeley DB: overflow data out of bounds on page {current}"
                ));
            }
            let take = remaining.min(ov_len);
            output.extend_from_slice(&page[header_size..header_size + take]);
            remaining -= take;
            current = next;
        }
        Ok(output)
    }

    fn parse_btree_item(
        &mut self,
        page: &'a [u8],
        offset: usize,
        endian: Endian,
        header_size: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        if offset + 3 > page.len() {
            return Err("Berkeley DB: btree item extends past page".to_string());
        }
        let len = read_u16(page, offset, endian)? as usize;
        let type_byte = page[offset + 2];
        if type_byte & B_DELETE != 0 {
            return Ok(None);
        }
        match type_byte & !B_DELETE {
            B_KEYDATA => {
                let start = offset
                    .checked_add(3)
                    .ok_or_else(|| "Berkeley DB: item offset overflow".to_string())?;
                let end = start
                    .checked_add(len)
                    .ok_or_else(|| "Berkeley DB: item length overflow".to_string())?;
                if end > page.len() {
                    return Err("Berkeley DB: btree key/data extends past page".to_string());
                }
                Ok(Some(page[start..end].to_vec()))
            }
            B_OVERFLOW => {
                if offset + 12 > page.len() {
                    return Err("Berkeley DB: truncated btree overflow item".to_string());
                }
                let overflow_pgno = read_u32(page, offset + 4, endian)?;
                let total_len = read_u32(page, offset + 8, endian)?;
                Ok(Some(self.read_overflow(
                    overflow_pgno,
                    total_len,
                    endian,
                    header_size,
                )?))
            }
            other => Err(format!("Berkeley DB: unsupported btree item type {other}")),
        }
    }

    fn parse_leaf_pairs(
        &mut self,
        page: &'a [u8],
        entries: usize,
        index_base: usize,
        endian: Endian,
        header_size: usize,
    ) -> Result<BytePairs, String> {
        if !entries.is_multiple_of(2) {
            return Err("Berkeley DB: odd number of leaf indices".to_string());
        }
        let mut pairs = Vec::with_capacity(entries / 2);
        for pair in 0..entries / 2 {
            let key_index = pair * 2;
            let data_index = key_index + 1;
            let key_offset = read_u16(page, index_base + key_index * 2, endian)? as usize;
            let data_offset = read_u16(page, index_base + data_index * 2, endian)? as usize;
            if key_offset < header_size
                || key_offset >= page.len()
                || data_offset < header_size
                || data_offset >= page.len()
            {
                return Err("Berkeley DB: invalid leaf item offset".to_string());
            }
            let key = self
                .parse_btree_item(page, key_offset, endian, header_size)?
                .ok_or_else(|| "Berkeley DB: deleted key in btree leaf".to_string())?;
            let data = self
                .parse_btree_item(page, data_offset, endian, header_size)?
                .ok_or_else(|| "Berkeley DB: deleted data in btree leaf".to_string())?;
            pairs.push((key, data));
        }
        Ok(pairs)
    }

    fn traverse_btree(
        &mut self,
        root: u32,
        endian: Endian,
        header_size: usize,
        entries: &mut Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), String> {
        if root == 0 {
            return Ok(());
        }
        let mut stack: Vec<(u32, usize)> = vec![(root, 0)];
        while let Some((pgno, depth)) = stack.pop() {
            if depth > MAX_DEPTH {
                return Err(format!(
                    "Berkeley DB: btree depth exceeds limit {MAX_DEPTH}"
                ));
            }
            if self.visited_pages.len() >= MAX_PAGES_VISITED {
                return Err(format!(
                    "Berkeley DB: visited page count exceeds limit {MAX_PAGES_VISITED}"
                ));
            }
            if !self.visited_pages.insert(pgno) {
                return Err(format!("Berkeley DB: page {pgno} visited twice (cycle)"));
            }
            self.pages_visited += 1;
            let page = self.page(pgno)?;
            let page_pgno = read_u32(page, 8, endian)?;
            if page_pgno != pgno {
                return Err(format!(
                    "Berkeley DB: page header {page_pgno} does not match page {pgno}"
                ));
            }
            let entries_count = read_u16(page, 20, endian)? as usize;
            let page_type = page[25];
            let index_base = header_size;
            let index_end = index_base
                .checked_add(
                    entries_count
                        .checked_mul(2)
                        .ok_or_else(|| "Berkeley DB: index overflow".to_string())?,
                )
                .ok_or_else(|| "Berkeley DB: index overflow".to_string())?;
            if index_end > page.len() {
                return Err("Berkeley DB: index array extends past page".to_string());
            }
            match page_type {
                P_IBTREE => {
                    let mut children = Vec::with_capacity(entries_count);
                    for index in 0..entries_count {
                        let item_offset = read_u16(page, index_base + index * 2, endian)? as usize;
                        if item_offset < header_size || item_offset + 12 > page.len() {
                            return Err("Berkeley DB: invalid internal item offset".to_string());
                        }
                        let child = read_u32(page, item_offset + 4, endian)?;
                        let _nrecs = read_u32(page, item_offset + 8, endian)?;
                        if child == 0 {
                            return Err("Berkeley DB: invalid internal child page 0".to_string());
                        }
                        children.push(child);
                    }
                    for child in children.into_iter().rev() {
                        stack.push((child, depth + 1));
                    }
                }
                P_LBTREE => {
                    let pairs = self.parse_leaf_pairs(
                        page,
                        entries_count,
                        index_base,
                        endian,
                        header_size,
                    )?;
                    for (key, data) in pairs {
                        if self.entries_visited >= MAX_ENTRIES {
                            return Err(format!(
                                "Berkeley DB: entry count exceeds limit {MAX_ENTRIES}"
                            ));
                        }
                        self.entries_visited += 1;
                        entries.push((key, data));
                    }
                }
                P_LDUP => {
                    return Err(
                        "Berkeley DB: off-page duplicate leaf pages are not decoded".to_string()
                    );
                }
                other => {
                    return Err(format!(
                        "Berkeley DB: unexpected btree page type {other} on page {pgno}"
                    ));
                }
            }
        }
        Ok(())
    }

    fn hash_item(
        &mut self,
        page: &'a [u8],
        index: usize,
        index_base: usize,
        endian: Endian,
        header_size: usize,
    ) -> Result<Vec<u8>, String> {
        let offset = read_u16(page, index_base + index * 2, endian)? as usize;
        if offset < header_size || offset >= page.len() {
            return Err("Berkeley DB: invalid hash item offset".to_string());
        }
        let boundary = if index == 0 {
            page.len()
        } else {
            read_u16(page, index_base + (index - 1) * 2, endian)? as usize
        };
        if boundary <= offset || boundary > page.len() {
            return Err("Berkeley DB: invalid hash item boundary".to_string());
        }
        let item = &page[offset..boundary];
        let item_type = item[0];
        match item_type {
            H_KEYDATA | H_DUPLICATE => {
                if item.len() < 2 {
                    return Err("Berkeley DB: truncated hash key/data item".to_string());
                }
                Ok(item[1..].to_vec())
            }
            H_OFFPAGE => {
                if item.len() < 12 {
                    return Err("Berkeley DB: truncated hash overflow item".to_string());
                }
                let pgno = read_u32(item, 4, endian)?;
                let total_len = read_u32(item, 8, endian)?;
                self.read_overflow(pgno, total_len, endian, header_size)
            }
            H_OFFDUP => {
                Err("Berkeley DB: hash off-page duplicate items are not decoded".to_string())
            }
            other => Err(format!("Berkeley DB: unsupported hash item type {other}")),
        }
    }

    fn parse_hash_page(
        &mut self,
        page: &'a [u8],
        endian: Endian,
        header_size: usize,
        entries: &mut Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<(), String> {
        let entries_count = read_u16(page, 20, endian)? as usize;
        if !entries_count.is_multiple_of(2) {
            return Err("Berkeley DB: odd number of hash indices".to_string());
        }
        let index_base = header_size;
        let index_end = index_base
            .checked_add(
                entries_count
                    .checked_mul(2)
                    .ok_or_else(|| "Berkeley DB: index overflow".to_string())?,
            )
            .ok_or_else(|| "Berkeley DB: index overflow".to_string())?;
        if index_end > page.len() {
            return Err("Berkeley DB: hash index array extends past page".to_string());
        }
        for pair in 0..entries_count / 2 {
            let key_index = pair * 2;
            let data_index = key_index + 1;
            let key = self.hash_item(page, key_index, index_base, endian, header_size)?;
            let data = self.hash_item(page, data_index, index_base, endian, header_size)?;
            if self.entries_visited >= MAX_ENTRIES {
                return Err(format!(
                    "Berkeley DB: entry count exceeds limit {MAX_ENTRIES}"
                ));
            }
            self.entries_visited += 1;
            entries.push((key, data));
        }
        Ok(())
    }
}

fn meta_json(meta: &Meta) -> Value {
    json!({
        "magic": format!("0x{:08x}", meta.magic),
        "magic_name": meta.magic_name,
        "version": meta.version,
        "page_size": meta.page_size,
        "encrypt_alg": meta.encrypt_alg,
        "page_type": meta.page_type,
        "meta_flags": meta.meta_flags,
        "checksummed": meta.checksummed,
        "free_page": meta.free,
        "last_pgno": meta.last_pgno,
        "nparts": meta.nparts,
        "key_count": meta.key_count,
        "record_count": meta.record_count,
        "flags": meta.flags,
        "uid": meta.uid,
        "endian": meta.endian.name(),
        "am": meta.am,
    })
}

/// Parse a Berkeley DB hash/btree file into deterministic JSON metadata and
/// logical key/value entries.
pub fn parse_berkeley_db(bytes: &[u8]) -> Result<Value, String> {
    let meta = parse_meta(bytes)?;
    let endian = meta.endian;
    let header_size = meta.page_header_size;
    let offset = &meta.am;
    let kind = offset
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let mut reader = Bdb {
        data: bytes,
        meta: &meta,
        visited_pages: BTreeSet::new(),
        pages_visited: 0,
        entries_visited: 0,
        overflow_pages_visited: 0,
    };
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut hash_pages_visited = 0usize;
    match kind {
        "btree" => {
            let root = offset.get("root").and_then(Value::as_u64).unwrap_or(0) as u32;
            reader.traverse_btree(root, endian, header_size, &mut entries)?;
        }
        "hash" => {
            let max_bucket = offset
                .get("max_bucket")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            if u64::from(max_bucket).saturating_add(1) > MAX_PAGES_VISITED as u64 {
                return Err(format!(
                    "Berkeley DB: hash bucket count exceeds limit {MAX_PAGES_VISITED}"
                ));
            }
            for bucket in 0..=max_bucket {
                let pgno = match bucket.checked_add(1) {
                    Some(value) => value,
                    None => break,
                };
                if pgno > meta.last_pgno {
                    break;
                }
                let page = reader.page(pgno)?;
                let page_type = page[25];
                if page_type == 0 {
                    continue;
                }
                if page_type != P_HASH && page_type != P_HASH_UNSORTED {
                    return Err(format!(
                        "Berkeley DB: unexpected hash bucket page type {page_type} on page {pgno}"
                    ));
                }
                let page_pgno = read_u32(page, 8, endian)?;
                if page_pgno != pgno {
                    return Err(format!(
                        "Berkeley DB: hash page header {page_pgno} does not match page {pgno}"
                    ));
                }
                reader.visited_pages.insert(pgno);
                reader.pages_visited += 1;
                hash_pages_visited += 1;
                reader.parse_hash_page(page, endian, header_size, &mut entries)?;
            }
        }
        "queue" => {}
        _ => return Err("Berkeley DB: unsupported metadata kind".to_string()),
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let logical_entries: Vec<Value> = entries
        .iter()
        .map(|(key, value)| {
            json!({
                "key": bytes_summary(key),
                "value": bytes_summary(value),
            })
        })
        .collect();
    let mut physical = Map::new();
    physical.insert("meta".to_string(), meta_json(&meta));
    physical.insert(
        "page_header_size".to_string(),
        Value::from(header_size as u64),
    );
    physical.insert(
        "pages_visited".to_string(),
        Value::from(reader.pages_visited as u64),
    );
    physical.insert(
        "hash_pages_visited".to_string(),
        Value::from(hash_pages_visited as u64),
    );
    physical.insert(
        "overflow_pages_visited".to_string(),
        Value::from(reader.overflow_pages_visited as u64),
    );
    physical.insert(
        "entries_visited".to_string(),
        Value::from(reader.entries_visited as u64),
    );
    physical.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    Ok(json!({
        "format": "berkeley-db",
        "logical": {
            "entries": Value::Array(logical_entries),
        },
        "physical": Value::Object(physical),
        "limitations": {
            "encrypted": false,
            "duplicate_pages": "off-page duplicate leaves/items are not decoded",
            "recno_queue_data": "metadata only",
        },
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/berkeley_db.rs"]
mod tests;
