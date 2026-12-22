//! Bounded parser for LMDB data files (`MDB_MAGIC` 0xBEEFC0DE).
//!
//! Parses both meta pages (64-bit and 32-bit pointer layouts, little/big
//! endian), selects the active meta page by transaction id, and traverses the
//! main B+tree branch/leaf pages with page-count, entry, depth and cycle caps.
//! Logical key/value summaries live under `logical`; physical meta/page-layout
//! details live under `physical` and are stripped before semantic comparison
//! so databases with identical logical entries but different page layouts
//! compare equal.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write as _;

const MDB_MAGIC: u32 = 0xBEEF_C0DE;
const MDB_DATA_VERSION: u32 = 1;
const P_INVALID_32: u64 = 0xFFFF_FFFF;
const P_INVALID_64: u64 = u64::MAX;
const P_BRANCH: u16 = 0x01;
const P_LEAF: u16 = 0x02;
const P_OVERFLOW: u16 = 0x04;
const P_META: u16 = 0x08;
const P_LEAF2: u16 = 0x20;
const P_SUBP: u16 = 0x40;
const F_BIGDATA: u16 = 0x01;
const F_SUBDATA: u16 = 0x02;
const F_DUPDATA: u16 = 0x04;
const MAX_PAGES_VISITED: usize = 100_000;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 32;
const MAX_SUBDB_DEPTH: usize = 4;
const MAX_NODES_PER_PAGE: usize = 32_768;
const MAX_PAGE_SIZE: u64 = 65_536;
const MAX_KEY_BYTES: usize = 1024 * 1024;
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

/// Detection helper: valid LMDB meta page header with magic 0xBEEFC0DE and
/// version 1 (64-bit or 32-bit page layout, either byte order).
pub(crate) fn is_lmdb_header(bytes: &[u8]) -> bool {
    for pointer_size in [8usize, 4usize] {
        for endian in [Endian::Little, Endian::Big] {
            if parse_meta_full(bytes, 0, 0, pointer_size, endian).is_some() {
                return true;
            }
        }
    }
    false
}

fn read_uint(data: &[u8], pos: usize, width: usize, endian: Endian) -> Result<u64, String> {
    if width == 0 || width > 8 {
        return Err(format!("LMDB: invalid integer width {width}"));
    }
    let end = pos
        .checked_add(width)
        .ok_or_else(|| "LMDB: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "LMDB: truncated field".to_string())?;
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

/// `MDB_node` stores `mn_lo`/`mn_hi` in swapped field order on big-endian
/// hosts (see `mdb.c`); normalize both to host-order (lo, hi) values.
fn read_node_lo_hi(data: &[u8], pos: usize, endian: Endian) -> Result<(u16, u16), String> {
    let first = read_u16(data, pos, endian)?;
    let second = read_u16(data, pos + 2, endian)?;
    match endian {
        Endian::Little => Ok((first, second)),
        Endian::Big => Ok((second, first)),
    }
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

#[derive(Clone)]
struct MdbDb {
    flags: u16,
    depth: u16,
    branch_pages: u64,
    leaf_pages: u64,
    overflow_pages: u64,
    entries: u64,
    root: u64,
}

impl MdbDb {
    fn to_json(&self, pointer_size: usize) -> Value {
        let invalid = if pointer_size >= 8 {
            P_INVALID_64
        } else {
            P_INVALID_32
        };
        json!({
            "flags": self.flags,
            "depth": self.depth,
            "branch_pages": self.branch_pages,
            "leaf_pages": self.leaf_pages,
            "overflow_pages": self.overflow_pages,
            "entries": self.entries,
            "root": if self.root == invalid { Value::Null } else { Value::from(self.root) },
        })
    }
}

#[derive(Clone)]
struct Meta {
    page_index: usize,
    magic: u32,
    version: u32,
    address: u64,
    mapsize: u64,
    free_db: MdbDb,
    main_db: MdbDb,
    last_pgno: u64,
    txnid: u64,
    page_size: u64,
    pointer_size: usize,
    endian: Endian,
}

fn read_meta_db(
    data: &[u8],
    offset: usize,
    pointer_size: usize,
    endian: Endian,
) -> Result<MdbDb, String> {
    let flags = read_u16(data, offset + 4, endian)?;
    let depth = read_u16(data, offset + 6, endian)?;
    let branch_pages = read_uint(data, offset + 8, pointer_size, endian)?;
    let leaf_pages = read_uint(data, offset + 8 + pointer_size, pointer_size, endian)?;
    let overflow_pages = read_uint(data, offset + 8 + pointer_size * 2, pointer_size, endian)?;
    let entries = read_uint(data, offset + 8 + pointer_size * 3, pointer_size, endian)?;
    let root = read_uint(data, offset + 8 + pointer_size * 4, pointer_size, endian)?;
    Ok(MdbDb {
        flags,
        depth,
        branch_pages,
        leaf_pages,
        overflow_pages,
        entries,
        root,
    })
}

fn meta_db_size(pointer_size: usize) -> usize {
    8 + pointer_size * 5
}

fn meta_size(pointer_size: usize) -> usize {
    8 + pointer_size * 2 + meta_db_size(pointer_size) * 2 + pointer_size * 2
}

fn parse_meta_full(
    data: &[u8],
    offset: usize,
    expected_page: usize,
    pointer_size: usize,
    endian: Endian,
) -> Option<Meta> {
    let header_size = pointer_size + 8;
    let meta_offset = offset.checked_add(header_size)?;
    let total = meta_offset.checked_add(meta_size(pointer_size))?;
    if total > data.len() {
        return None;
    }
    let pgno = read_uint(data, offset, pointer_size, endian).ok()?;
    let flags = read_u16(
        data,
        offset.checked_add(pointer_size)?.checked_add(2)?,
        endian,
    )
    .ok()?;
    if pgno != expected_page as u64 || flags & P_META == 0 {
        return None;
    }
    let magic = read_u32(data, meta_offset, endian).ok()?;
    let version = read_u32(data, meta_offset + 4, endian).ok()?;
    if magic != MDB_MAGIC || version != MDB_DATA_VERSION {
        return None;
    }
    let address = read_uint(data, meta_offset + 8, pointer_size, endian).ok()?;
    let mapsize = read_uint(data, meta_offset + 8 + pointer_size, pointer_size, endian).ok()?;
    let free_offset = meta_offset + 8 + pointer_size * 2;
    let pad = read_u32(data, free_offset, endian).ok()?;
    let free_db = read_meta_db(data, free_offset, pointer_size, endian).ok()?;
    let main_offset = free_offset.checked_add(meta_db_size(pointer_size))?;
    let main_db = read_meta_db(data, main_offset, pointer_size, endian).ok()?;
    let last_offset = main_offset.checked_add(meta_db_size(pointer_size))?;
    let last_pgno = read_uint(data, last_offset, pointer_size, endian).ok()?;
    let txnid = read_uint(data, last_offset + pointer_size, pointer_size, endian).ok()?;
    let page_size = u64::from(pad);
    if !(512..=MAX_PAGE_SIZE).contains(&page_size)
        || !page_size.is_power_of_two()
        || page_size < (header_size + meta_size(pointer_size)) as u64
    {
        return None;
    }
    Some(Meta {
        page_index: expected_page,
        magic,
        version,
        address,
        mapsize,
        free_db,
        main_db,
        last_pgno,
        txnid,
        page_size,
        pointer_size,
        endian,
    })
}

struct LmdbReader<'a> {
    data: &'a [u8],
    page_size: usize,
    pointer_size: usize,
    endian: Endian,
    visited_pages: BTreeSet<u64>,
    pages_visited: usize,
    branch_pages_visited: usize,
    leaf_pages_visited: usize,
    entries_visited: usize,
}

impl<'a> LmdbReader<'a> {
    fn invalid_page(&self) -> u64 {
        if self.pointer_size >= 8 {
            P_INVALID_64
        } else {
            P_INVALID_32
        }
    }

    fn read_page(&self, pgno: u64) -> Result<&'a [u8], String> {
        if pgno < 2 {
            return Err(format!("LMDB: invalid data page number {pgno}"));
        }
        let offset = pgno
            .checked_mul(self.page_size as u64)
            .ok_or_else(|| "LMDB: page offset overflow".to_string())?;
        let offset_usize = usize::try_from(offset)
            .map_err(|_| "LMDB: page offset exceeds address space".to_string())?;
        let end = offset_usize
            .checked_add(self.page_size)
            .ok_or_else(|| "LMDB: page range overflow".to_string())?;
        self.data
            .get(offset_usize..end)
            .ok_or_else(|| format!("LMDB: page {pgno} extends past file"))
    }

    fn node_value(
        &self,
        page: &'a [u8],
        node_offset: usize,
        key_size: usize,
        flags: u16,
        data_size: usize,
    ) -> Result<&'a [u8], String> {
        if flags & F_BIGDATA != 0 {
            let header_size = self.pointer_size + 8;
            let pgno_offset = node_offset
                .checked_add(8)
                .and_then(|value| value.checked_add(key_size))
                .ok_or_else(|| "LMDB: node overflow".to_string())?;
            let end = pgno_offset
                .checked_add(self.pointer_size)
                .ok_or_else(|| "LMDB: node overflow".to_string())?;
            if end > page.len() {
                return Err("LMDB: big-data node extends past page".to_string());
            }
            let overflow_pgno = read_uint(page, pgno_offset, self.pointer_size, self.endian)?;
            if overflow_pgno < 2 || overflow_pgno == self.invalid_page() {
                return Err(format!("LMDB: invalid overflow page {overflow_pgno}"));
            }
            let overflow_offset = overflow_pgno
                .checked_mul(self.page_size as u64)
                .ok_or_else(|| "LMDB: overflow page offset overflow".to_string())?;
            let overflow_offset = usize::try_from(overflow_offset)
                .map_err(|_| "LMDB: overflow page offset exceeds address space".to_string())?;
            let overflow_end = overflow_offset
                .checked_add(self.page_size)
                .ok_or_else(|| "LMDB: overflow page range overflow".to_string())?;
            let overflow_page = self
                .data
                .get(overflow_offset..overflow_end)
                .ok_or_else(|| format!("LMDB: overflow page {overflow_pgno} extends past file"))?;
            let page_pgno = read_uint(overflow_page, 0, self.pointer_size, self.endian)?;
            let page_flags = read_u16(overflow_page, self.pointer_size + 2, self.endian)?;
            if page_pgno != overflow_pgno || page_flags & P_OVERFLOW == 0 {
                return Err(format!(
                    "LMDB: page {overflow_pgno} is not an overflow page"
                ));
            }
            let overflow_pages =
                read_u32(overflow_page, self.pointer_size + 4, self.endian)? as usize;
            if overflow_pages == 0 {
                return Err("LMDB: overflow page count is zero".to_string());
            }
            let available = overflow_pages
                .checked_mul(self.page_size)
                .and_then(|total| total.checked_sub(header_size))
                .ok_or_else(|| "LMDB: overflow size overflow".to_string())?;
            if data_size > available {
                return Err("LMDB: overflow value exceeds page chain".to_string());
            }
            let data_start = overflow_offset
                .checked_add(header_size)
                .ok_or_else(|| "LMDB: overflow data offset overflow".to_string())?;
            let data_end = data_start
                .checked_add(data_size)
                .ok_or_else(|| "LMDB: overflow data end overflow".to_string())?;
            self.data
                .get(data_start..data_end)
                .ok_or_else(|| "LMDB: overflow data extends past file".to_string())
        } else {
            let data_start = node_offset
                .checked_add(8)
                .and_then(|value| value.checked_add(key_size))
                .ok_or_else(|| "LMDB: node overflow".to_string())?;
            let data_end = data_start
                .checked_add(data_size)
                .ok_or_else(|| "LMDB: node data overflow".to_string())?;
            if data_end > page.len() {
                return Err("LMDB: node data extends past page".to_string());
            }
            Ok(&page[data_start..data_end])
        }
    }

    fn parse_db_record(&self, bytes: &[u8]) -> Result<MdbDb, String> {
        if bytes.len() < meta_db_size(self.pointer_size) {
            return Err("LMDB: truncated sub-database record".to_string());
        }
        read_meta_db(bytes, 0, self.pointer_size, self.endian)
    }

    fn collect_db(&mut self, root: u64, depth: usize) -> Result<Vec<(Vec<u8>, Value)>, String> {
        if root == self.invalid_page() {
            return Ok(Vec::new());
        }
        if depth > MAX_SUBDB_DEPTH {
            return Err(format!(
                "LMDB: sub-database depth exceeds limit {MAX_SUBDB_DEPTH}"
            ));
        }
        let mut entries: Vec<(Vec<u8>, Value)> = Vec::new();
        let mut stack: Vec<(u64, usize)> = vec![(root, 0)];
        while let Some((pgno, page_depth)) = stack.pop() {
            if page_depth > MAX_DEPTH {
                return Err(format!("LMDB: B-tree depth exceeds limit {MAX_DEPTH}"));
            }
            if self.visited_pages.len() >= MAX_PAGES_VISITED {
                return Err(format!(
                    "LMDB: visited page count exceeds limit {MAX_PAGES_VISITED}"
                ));
            }
            if !self.visited_pages.insert(pgno) {
                return Err(format!(
                    "LMDB: page {pgno} visited twice (cycle or shared page)"
                ));
            }
            self.pages_visited += 1;
            let page = self.read_page(pgno)?;
            let header_size = self.pointer_size + 8;
            let page_pgno = read_uint(page, 0, self.pointer_size, self.endian)?;
            let flags = read_u16(page, self.pointer_size + 2, self.endian)?;
            let lower = read_u16(page, self.pointer_size + 4, self.endian)? as usize;
            let upper = read_u16(page, self.pointer_size + 6, self.endian)? as usize;
            if page_pgno != pgno {
                return Err(format!(
                    "LMDB: page header page number {page_pgno} does not match {pgno}"
                ));
            }
            if flags & (P_META | P_OVERFLOW) != 0 {
                return Err(format!(
                    "LMDB: unexpected page type flags 0x{flags:04x} on page {pgno}"
                ));
            }
            if flags & P_LEAF2 != 0 {
                return Err("LMDB: LEAF2 duplicate-fixed pages are not decoded".to_string());
            }
            if flags & P_SUBP != 0 {
                return Err("LMDB: sub-pages are not decoded as top-level pages".to_string());
            }
            if lower < header_size
                || lower > upper
                || upper > self.page_size
                || !(lower - header_size).is_multiple_of(2)
            {
                return Err(format!("LMDB: invalid page bounds on page {pgno}"));
            }
            let node_count = (lower - header_size) / 2;
            if node_count > MAX_NODES_PER_PAGE {
                return Err(format!(
                    "LMDB: node count {node_count} exceeds limit {MAX_NODES_PER_PAGE}"
                ));
            }
            if flags & P_BRANCH != 0 {
                if flags & P_LEAF != 0 {
                    return Err(format!("LMDB: page {pgno} is both branch and leaf"));
                }
                self.branch_pages_visited += 1;
                let mut children = Vec::with_capacity(node_count);
                for index in 0..node_count {
                    let ptr_offset = header_size + index * 2;
                    let node_offset = read_u16(page, ptr_offset, self.endian)? as usize;
                    if node_offset < header_size || node_offset + 8 > page.len() {
                        return Err(format!("LMDB: invalid branch node pointer on page {pgno}"));
                    }
                    let (lo, hi) = read_node_lo_hi(page, node_offset, self.endian)?;
                    let node_flags = read_u16(page, node_offset + 4, self.endian)?;
                    let key_size = read_u16(page, node_offset + 6, self.endian)? as usize;
                    if node_offset + 8 + key_size > page.len() {
                        return Err(format!("LMDB: branch key extends past page {pgno}"));
                    }
                    let mut child = u64::from(lo) | (u64::from(hi) << 16);
                    if self.pointer_size >= 8 {
                        child |= u64::from(node_flags) << 32;
                    }
                    if child == self.invalid_page() {
                        return Err(format!("LMDB: invalid child page on page {pgno}"));
                    }
                    children.push(child);
                }
                for child in children.into_iter().rev() {
                    stack.push((child, page_depth + 1));
                }
            } else if flags & P_LEAF != 0 {
                self.leaf_pages_visited += 1;
                for index in 0..node_count {
                    if self.entries_visited >= MAX_ENTRIES {
                        return Err(format!("LMDB: entry count exceeds limit {MAX_ENTRIES}"));
                    }
                    let ptr_offset = header_size + index * 2;
                    let node_offset = read_u16(page, ptr_offset, self.endian)? as usize;
                    if node_offset < header_size || node_offset + 8 > page.len() {
                        return Err(format!("LMDB: invalid leaf node pointer on page {pgno}"));
                    }
                    let (lo, hi) = read_node_lo_hi(page, node_offset, self.endian)?;
                    let node_flags = read_u16(page, node_offset + 4, self.endian)?;
                    let key_size = read_u16(page, node_offset + 6, self.endian)? as usize;
                    let data_size = usize::from(lo) | (usize::from(hi) << 16);
                    if key_size > MAX_KEY_BYTES {
                        return Err(format!(
                            "LMDB: key size {key_size} exceeds limit {MAX_KEY_BYTES}"
                        ));
                    }
                    let key_start = node_offset
                        .checked_add(8)
                        .ok_or_else(|| "LMDB: node overflow".to_string())?;
                    let key_end = key_start
                        .checked_add(key_size)
                        .ok_or_else(|| "LMDB: key overflow".to_string())?;
                    if key_end > page.len() {
                        return Err(format!("LMDB: key extends past page {pgno}"));
                    }
                    let key = page[key_start..key_end].to_vec();
                    let value =
                        self.node_value(page, node_offset, key_size, node_flags, data_size)?;
                    self.entries_visited += 1;
                    if node_flags & F_DUPDATA != 0 && node_flags & F_SUBDATA == 0 {
                        entries.push((
                            key.clone(),
                            json!({
                                "kind": "duplicates",
                                "key": bytes_summary(&key),
                                "flags": node_flags,
                                "value": bytes_summary(value),
                            }),
                        ));
                    } else if node_flags & F_SUBDATA != 0 {
                        let sub_db = self.parse_db_record(value)?;
                        let sub_entries = self.collect_db(sub_db.root, depth + 1)?;
                        let sorted_entries: Vec<Value> =
                            sub_entries.into_iter().map(|(_, value)| value).collect();
                        entries.push((
                            key.clone(),
                            json!({
                                "kind": "named_database",
                                "key": bytes_summary(&key),
                                "flags": sub_db.flags,
                                "entries": sorted_entries,
                            }),
                        ));
                    } else {
                        entries.push((
                            key.clone(),
                            json!({
                                "kind": "value",
                                "key": bytes_summary(&key),
                                "value": bytes_summary(value),
                            }),
                        ));
                    }
                }
            } else {
                return Err(format!(
                    "LMDB: page {pgno} has unknown page flags 0x{flags:04x}"
                ));
            }
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(entries)
    }
}

fn meta_json(meta: &Meta) -> Value {
    json!({
        "page": meta.page_index,
        "magic": format!("0x{:08x}", meta.magic),
        "version": meta.version,
        "address": meta.address,
        "map_size": meta.mapsize,
        "last_pgno": meta.last_pgno,
        "txnid": meta.txnid,
        "page_size": meta.page_size,
        "free_db": meta.free_db.to_json(meta.pointer_size),
        "main_db": meta.main_db.to_json(meta.pointer_size),
    })
}

/// Parse an LMDB data file into deterministic JSON metadata and logical entries.
pub fn parse_lmdb(bytes: &[u8]) -> Result<Value, String> {
    let mut candidates: Vec<(Meta, Option<Meta>)> = Vec::new();
    for pointer_size in [8usize, 4usize] {
        for endian in [Endian::Little, Endian::Big] {
            let Some(meta0) = parse_meta_full(bytes, 0, 0, pointer_size, endian) else {
                continue;
            };
            let page_size = usize::try_from(meta0.page_size)
                .map_err(|_| "LMDB: page size exceeds address space".to_string())?;
            let meta1 = parse_meta_full(bytes, page_size, 1, pointer_size, endian).filter(|meta| {
                meta.page_size == meta0.page_size
                    && meta.pointer_size == pointer_size
                    && meta.endian == endian
            });
            candidates.push((meta0, meta1));
        }
    }
    let Some((meta0, meta1)) = candidates.into_iter().next() else {
        return Err("LMDB: valid meta page not found".to_string());
    };
    if meta0.page_index != 0 {
        return Err("LMDB: invalid meta page index".to_string());
    }
    let (active, active_page) = match &meta1 {
        Some(meta1) if meta1.txnid >= meta0.txnid => (meta1.clone(), 1usize),
        Some(_) => (meta0.clone(), 0usize),
        None => (meta0.clone(), 0usize),
    };
    let page_size = usize::try_from(active.page_size)
        .map_err(|_| "LMDB: page size exceeds address space".to_string())?;
    let pointer_size = active.pointer_size;
    let endian = active.endian;
    let invalid_page = if pointer_size >= 8 {
        P_INVALID_64
    } else {
        P_INVALID_32
    };
    let mut reader = LmdbReader {
        data: bytes,
        page_size,
        pointer_size,
        endian,
        visited_pages: BTreeSet::new(),
        pages_visited: 0,
        branch_pages_visited: 0,
        leaf_pages_visited: 0,
        entries_visited: 0,
    };
    let main_entries = reader.collect_db(active.main_db.root, 0)?;
    let logical_entries: Vec<Value> = main_entries.into_iter().map(|(_, value)| value).collect();
    let mut physical = Map::new();
    physical.insert("page_size".to_string(), Value::from(active.page_size));
    physical.insert("pointer_size".to_string(), Value::from(pointer_size as u64));
    physical.insert(
        "endian".to_string(),
        Value::String(endian.name().to_string()),
    );
    physical.insert("map_address".to_string(), Value::from(active.address));
    physical.insert("map_size".to_string(), Value::from(active.mapsize));
    physical.insert("last_pgno".to_string(), Value::from(active.last_pgno));
    physical.insert("txnid".to_string(), Value::from(active.txnid));
    physical.insert(
        "active_meta_page".to_string(),
        Value::from(active_page as u64),
    );
    physical.insert(
        "meta_pages".to_string(),
        Value::Array(vec![
            meta_json(&meta0),
            match &meta1 {
                Some(meta) => meta_json(meta),
                None => json!({"page": 1, "valid": false}),
            },
        ]),
    );
    physical.insert("free_db".to_string(), active.free_db.to_json(pointer_size));
    physical.insert("main_db".to_string(), active.main_db.to_json(pointer_size));
    physical.insert(
        "summary".to_string(),
        json!({
            "pages_visited": reader.pages_visited,
            "branch_pages_visited": reader.branch_pages_visited,
            "leaf_pages_visited": reader.leaf_pages_visited,
            "entries": reader.entries_visited,
            "main_root": if active.main_db.root == invalid_page { Value::Null } else { Value::from(active.main_db.root) },
            "main_depth": active.main_db.depth,
            "main_entries_declared": active.main_db.entries,
        }),
    );
    Ok(json!({
        "format": "lmdb",
        "logical": {
            "entries": Value::Array(logical_entries),
        },
        "physical": Value::Object(physical),
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/lmdb.rs"]
mod tests;
