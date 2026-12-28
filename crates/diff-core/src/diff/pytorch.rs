//! Bounded parser for ZIP-based PyTorch checkpoints (`.pt`, `.pth`, `.ckpt`).
//!
//! PyTorch's current serialization format is a ZIP archive containing
//! `archive/data.pkl` (a Python pickle program with persistent storage IDs),
//! `archive/version`, `archive/byteorder` and `archive/data/<key>` storage
//! payloads. This parser never executes Python: it validates the ZIP
//! directory under entry/size caps, hashes entry payloads with streaming
//! SHA-256, and runs a bounded, no-execution pickle virtual machine that
//! reconstructs metadata containers and extracts `_rebuild_tensor_v2`-family
//! tensor records and their storage persistent IDs.
//!
//! Tensor payloads with supported scalar dtypes and validated layouts are
//! decoded on demand into bounded numeric statistics; unsupported dtypes or
//! invalid layouts record an explicit `stats_status` marker instead.
//!
//! Limitations: arbitrary Python objects are not instantiated and reducer
//! results are recorded symbolically (their arguments/state are scanned for
//! nested tensors); legacy non-ZIP torch serialization is rejected and falls
//! back to binary diff.

use crate::diff::tensor_stats::{
    Endian, RawComparison, ScalarType, compare_indexed, decode_scalar, element_count,
    pytorch_scalar_type, sampling_stride, summarize_indexed,
};
use crate::model::NumericComparison;
use crate::panic_guard::catch_silent;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{Cursor, Read};
use std::rc::Rc;

const DETECT_WINDOW_BYTES: usize = 4096;

const MAX_ZIP_ENTRIES: usize = 16_384;
const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PICKLE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_META_BYTES: u64 = 256;

const MAX_PICKLE_OPS: usize = 2_000_000;
const MAX_PICKLE_STACK: usize = 100_000;
const MAX_PICKLE_MEMO: usize = 1_000_000;
const MAX_PICKLE_STRING: usize = 4 * 1024 * 1024;
const MAX_PICKLE_STRINGS_TOTAL: usize = 32 * 1024 * 1024;
const MAX_PICKLE_ITEMS_TOTAL: usize = 1_000_000;

const MAX_TRAVERSAL_DEPTH: usize = 64;
const MAX_TRAVERSAL_NODES: usize = 500_000;
const MAX_TENSORS: usize = 100_000;
const MAX_STORAGES: usize = 1_000_000;
const MAX_TENSOR_DIMS: usize = 256;
const MAX_GATHER_INDEX_OPS: u64 = 32_000_000;

pub(crate) fn is_zip_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

/// Detection helper for ZIP-based PyTorch archives: the leading ZIP header
/// window contains a local entry whose path is `data.pkl` (commonly
/// `archive/data.pkl`). Extension fallback is handled in `detect.rs`.
pub(crate) fn looks_like_pytorch_zip(bytes: &[u8]) -> bool {
    if !(bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x07\x08")) {
        return false;
    }
    let limit = bytes.len().min(DETECT_WINDOW_BYTES);
    let header = match bytes.get(..limit) {
        Some(header) => header,
        None => return false,
    };
    let mut pos = 0usize;
    while pos + 4 <= header.len() {
        let Some(relative) = header[pos..]
            .windows(4)
            .position(|window| window == b"PK\x03\x04")
        else {
            break;
        };
        let at = pos.saturating_add(relative);
        let header_end = at.saturating_add(30);
        if header_end <= header.len() {
            let name_len = u16::from_le_bytes([header[at + 26], header[at + 27]]) as usize;
            let name_start = header_end;
            let name_end = name_start.saturating_add(name_len);
            if let Some(name_bytes) = header.get(name_start..name_end)
                && let Ok(name) = std::str::from_utf8(name_bytes)
                && (name == "data.pkl" || name.ends_with("/data.pkl"))
            {
                return true;
            }
        }
        pos = at.saturating_add(4);
    }
    false
}

/// Parse a PyTorch checkpoint archive into a deterministic JSON summary.
pub fn parse_pytorch(bytes: &[u8]) -> Result<Value, String> {
    match catch_silent(|| parse_pytorch_inner(bytes)) {
        Ok(result) => result,
        Err(()) => Err("pytorch: archive parser panicked".to_string()),
    }
}

struct RawZipEntry {
    index: usize,
    name: String,
    size: u64,
    is_dir: bool,
    encrypted: bool,
    compression: zip::CompressionMethod,
}

struct EntrySummary {
    bytes: u64,
    sha256: String,
    compression: String,
}

fn parse_pytorch_inner(bytes: &[u8]) -> Result<Value, String> {
    if !is_zip_signature(bytes) {
        return Err("not a PyTorch ZIP archive: missing ZIP signature".to_string());
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("pytorch: invalid ZIP archive: {error}"))?;
    let total_entries = archive.len();
    if total_entries > MAX_ZIP_ENTRIES {
        return Err(format!(
            "pytorch: archive has {total_entries} entries, exceeding limit {MAX_ZIP_ENTRIES}"
        ));
    }

    let mut raw_entries = Vec::with_capacity(total_entries);
    for index in 0..total_entries {
        let raw = archive
            .by_index_raw(index)
            .map_err(|error| format!("pytorch: invalid ZIP entry #{index}: {error}"))?;
        raw_entries.push(RawZipEntry {
            index,
            name: raw.name().to_string(),
            size: raw.size(),
            is_dir: raw.is_dir(),
            encrypted: raw.encrypted(),
            compression: raw.compression(),
        });
    }

    let mut data_pkl: Option<usize> = None;
    for (position, entry) in raw_entries.iter().enumerate() {
        if entry.is_dir {
            continue;
        }
        let is_data_pkl = entry.name == "data.pkl" || entry.name.ends_with("/data.pkl");
        if !is_data_pkl {
            continue;
        }
        match data_pkl {
            Some(existing)
                if {
                    let current = &raw_entries[existing];
                    (current.name.len(), current.name.as_str())
                        <= (entry.name.len(), entry.name.as_str())
                } => {}
            _ => data_pkl = Some(position),
        }
    }
    let Some(data_position) = data_pkl else {
        return Err("pytorch: archive does not contain a data.pkl entry".to_string());
    };
    let data_pkl_entry = &raw_entries[data_position];
    let data_pkl_name = data_pkl_entry.name.clone();
    let data_pkl_index = data_pkl_entry.index;
    let prefix = match data_pkl_name.rsplit_once('/') {
        Some((prefix, _)) => prefix.to_string(),
        None => String::new(),
    };

    let mut entries: BTreeMap<String, EntrySummary> = BTreeMap::new();
    let mut entry_indices: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_bytes: u64 = 0;
    for entry in &raw_entries {
        if entry.is_dir {
            continue;
        }
        if entry.encrypted {
            return Err(format!(
                "pytorch: encrypted ZIP entry '{}' is not supported",
                entry.name
            ));
        }
        if entry.size > MAX_ENTRY_BYTES {
            return Err(format!(
                "pytorch: ZIP entry '{}' is {} bytes, exceeding limit {MAX_ENTRY_BYTES}",
                entry.name, entry.size
            ));
        }
        let (entry_bytes, digest) = hash_zip_entry(&mut archive, entry.index, &entry.name)?;
        total_bytes = total_bytes
            .checked_add(entry_bytes)
            .ok_or_else(|| "pytorch: total archive bytes overflow".to_string())?;
        if total_bytes > MAX_TOTAL_BYTES {
            return Err(format!(
                "pytorch: expanded archive size exceeds limit {MAX_TOTAL_BYTES} bytes"
            ));
        }
        entries.insert(
            entry.name.clone(),
            EntrySummary {
                bytes: entry_bytes,
                sha256: digest,
                compression: compression_name(entry.compression),
            },
        );
        entry_indices.insert(entry.name.clone(), entry.index);
    }

    let pickle_bytes =
        read_entry_bounded(&mut archive, data_pkl_index, MAX_PICKLE_BYTES, "data.pkl")?;

    let version_name = meta_entry_name(&prefix, "version");
    let byteorder_name = meta_entry_name(&prefix, "byteorder");
    let version = read_named_entry(
        &mut archive,
        &raw_entries,
        &version_name,
        MAX_META_BYTES,
        "version",
    )?
    .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string());
    let byteorder = read_named_entry(
        &mut archive,
        &raw_entries,
        &byteorder_name,
        MAX_META_BYTES,
        "byteorder",
    )?
    .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string());

    let (protocol, root) = parse_pickle_program(&pickle_bytes)?;
    let mut extractor = Extractor::default();
    extractor.walk(&root, "", 0);
    if extractor.truncated {
        return Err("pytorch: pickle metadata exceeds traversal limits".to_string());
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("pytorch".to_string()));

    let mut archive_obj = Map::new();
    archive_obj.insert("entry_count".to_string(), Value::from(total_entries as u64));
    archive_obj.insert("file_count".to_string(), Value::from(entries.len() as u64));
    archive_obj.insert("total_bytes".to_string(), Value::from(total_bytes));
    archive_obj.insert("data_pkl".to_string(), Value::String(data_pkl_name.clone()));
    archive_obj.insert("prefix".to_string(), Value::String(prefix.clone()));
    let mut entry_values = Map::new();
    for (name, summary) in &entries {
        let mut object = Map::new();
        object.insert("bytes".to_string(), Value::from(summary.bytes));
        object.insert("sha256".to_string(), Value::String(summary.sha256.clone()));
        object.insert(
            "compression".to_string(),
            Value::String(summary.compression.clone()),
        );
        entry_values.insert(name.clone(), Value::Object(object));
    }
    archive_obj.insert("entries".to_string(), Value::Object(entry_values));
    out.insert("archive".to_string(), Value::Object(archive_obj));

    if let Some(version) = version {
        out.insert("archive_version".to_string(), Value::String(version));
    }
    let stats_endian = match byteorder.as_deref() {
        None | Some("little") => Some(Endian::Little),
        Some("big") => Some(Endian::Big),
        Some(_) => None,
    };
    let tensor_stats = compute_pytorch_tensor_stats(
        &mut archive,
        &prefix,
        &entries,
        &entry_indices,
        &extractor,
        stats_endian,
    );
    if let Some(byteorder) = byteorder {
        out.insert("byteorder".to_string(), Value::String(byteorder));
    }

    let mut pickle_obj = Map::new();
    if let Some(protocol) = protocol {
        pickle_obj.insert("protocol".to_string(), Value::from(protocol));
    }

    let mut tensors_values = Map::new();
    let mut dtype_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut total_parameters: u64 = 0;
    for (name, info) in &extractor.tensors {
        let mut object = Map::new();
        if let Some(storage_key) = &info.storage_key {
            object.insert(
                "storage_key".to_string(),
                Value::String(storage_key.clone()),
            );
        }
        if let Some(storage_type) = &info.storage_type {
            object.insert(
                "storage_type".to_string(),
                Value::String(storage_type.clone()),
            );
        }
        if let Some(dtype) = &info.dtype {
            object.insert("dtype".to_string(), Value::String(dtype.clone()));
            *dtype_counts.entry(dtype.clone()).or_default() += 1;
        }
        if let Some(shape) = &info.shape {
            object.insert(
                "shape".to_string(),
                Value::Array(shape.iter().map(|dim| Value::from(*dim)).collect()),
            );
            if let Some(numel) = info.numel {
                object.insert("numel".to_string(), Value::from(numel));
                total_parameters = total_parameters.saturating_add(numel);
            }
        }
        if let Some(offset) = info.storage_offset {
            object.insert("storage_offset".to_string(), Value::from(offset));
        }
        if let Some(stride) = &info.stride {
            object.insert(
                "stride".to_string(),
                Value::Array(stride.iter().map(|value| Value::from(*value)).collect()),
            );
        }
        if let Some(requires_grad) = info.requires_grad {
            object.insert("requires_grad".to_string(), Value::Bool(requires_grad));
        }
        if let Some(outcome) = tensor_stats.get(name) {
            match outcome {
                TensorStatsOutcome::Stats(stats) => {
                    object.insert("stats".to_string(), stats.clone());
                }
                TensorStatsOutcome::Status(status) => {
                    object.insert(
                        "stats_status".to_string(),
                        Value::String((*status).to_string()),
                    );
                }
            }
        }
        tensors_values.insert(name.clone(), Value::Object(object));
    }
    pickle_obj.insert("tensors".to_string(), Value::Object(tensors_values));

    let mut storages_values = Map::new();
    let mut total_storage_bytes: u64 = 0;
    for (key, info) in &extractor.storages {
        let mut object = Map::new();
        if let Some(storage_type) = &info.storage_type {
            object.insert(
                "storage_type".to_string(),
                Value::String(storage_type.clone()),
            );
        }
        if let Some(dtype) = &info.dtype {
            object.insert("dtype".to_string(), Value::String(dtype.clone()));
        }
        if let Some(location) = &info.location {
            object.insert("location".to_string(), Value::String(location.clone()));
        }
        if let Some(numel) = info.numel {
            object.insert("numel".to_string(), Value::from(numel));
        }
        let zip_entry = storage_entry_name(&prefix, key);
        object.insert("zip_entry".to_string(), Value::String(zip_entry.clone()));
        let expected_bytes = info
            .numel
            .zip(info.dtype.as_deref().and_then(dtype_itemsize))
            .and_then(|(numel, itemsize)| numel.checked_mul(itemsize));
        if let Some(expected_bytes) = expected_bytes {
            object.insert("expected_bytes".to_string(), Value::from(expected_bytes));
        }
        match entries.get(&zip_entry) {
            Some(entry) => {
                object.insert("present".to_string(), Value::Bool(true));
                object.insert("bytes".to_string(), Value::from(entry.bytes));
                object.insert("sha256".to_string(), Value::String(entry.sha256.clone()));
                total_storage_bytes = total_storage_bytes.saturating_add(entry.bytes);
                if let Some(expected_bytes) = expected_bytes {
                    object.insert(
                        "bytes_match".to_string(),
                        Value::Bool(entry.bytes == expected_bytes),
                    );
                }
            }
            None => {
                object.insert("present".to_string(), Value::Bool(false));
            }
        }
        storages_values.insert(key.clone(), Value::Object(object));
    }
    pickle_obj.insert("storages".to_string(), Value::Object(storages_values));
    out.insert("pickle".to_string(), Value::Object(pickle_obj));

    let mut summary = Map::new();
    summary.insert(
        "tensor_count".to_string(),
        Value::from(extractor.tensors.len() as u64),
    );
    summary.insert(
        "storage_count".to_string(),
        Value::from(extractor.storages.len() as u64),
    );
    summary.insert(
        "total_tensor_parameters".to_string(),
        Value::from(total_parameters),
    );
    summary.insert(
        "total_storage_bytes".to_string(),
        Value::from(total_storage_bytes),
    );
    let mut dtype_values = Map::new();
    for (dtype, count) in dtype_counts {
        dtype_values.insert(dtype, Value::from(count));
    }
    summary.insert("dtype_counts".to_string(), Value::Object(dtype_values));
    out.insert("summary".to_string(), Value::Object(summary));

    Ok(Value::Object(out))
}

fn meta_entry_name(prefix: &str, base: &str) -> String {
    if prefix.is_empty() {
        base.to_string()
    } else {
        format!("{prefix}/{base}")
    }
}

fn storage_entry_name(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        format!("data/{key}")
    } else {
        format!("{prefix}/data/{key}")
    }
}

fn compression_name(method: zip::CompressionMethod) -> String {
    match method {
        zip::CompressionMethod::Stored => "stored".to_string(),
        zip::CompressionMethod::Deflated => "deflate".to_string(),
        zip::CompressionMethod::Bzip2 => "bzip2".to_string(),
        zip::CompressionMethod::Zstd => "zstd".to_string(),
        zip::CompressionMethod::Lzma => "lzma".to_string(),
        zip::CompressionMethod::Deflate64 => "deflate64".to_string(),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn hash_zip_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
    label: &str,
) -> Result<(u64, String), String> {
    let mut file = archive
        .by_index(index)
        .map_err(|error| format!("pytorch: cannot open ZIP entry '{label}': {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("pytorch: cannot read ZIP entry '{label}': {error}"))?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| "pytorch: entry size overflow".to_string())?;
        if total > MAX_ENTRY_BYTES {
            return Err(format!(
                "pytorch: ZIP entry '{label}' exceeds limit {MAX_ENTRY_BYTES} bytes"
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((total, hex_digest(hasher.finalize())))
}

fn read_entry_bounded(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
    limit: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut file = archive
        .by_index(index)
        .map_err(|error| format!("pytorch: cannot open {label}: {error}"))?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let remaining = limit.saturating_add(1).saturating_sub(total);
        if remaining == 0 {
            return Err(format!("pytorch: {label} exceeds limit of {limit} bytes"));
        }
        let want = match usize::try_from(remaining.min(buffer.len() as u64)) {
            Ok(value) => value,
            Err(_) => buffer.len(),
        };
        let read = file
            .read(&mut buffer[..want])
            .map_err(|error| format!("pytorch: cannot read {label}: {error}"))?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| "pytorch: entry size overflow".to_string())?;
        if total > limit {
            return Err(format!("pytorch: {label} exceeds limit of {limit} bytes"));
        }
        data.extend_from_slice(&buffer[..read]);
    }
    Ok(data)
}

fn read_named_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    raw_entries: &[RawZipEntry],
    name: &str,
    limit: u64,
    label: &str,
) -> Result<Option<Vec<u8>>, String> {
    let Some(entry) = raw_entries
        .iter()
        .find(|entry| !entry.is_dir && entry.name == name)
    else {
        return Ok(None);
    };
    if entry.encrypted {
        return Err(format!(
            "pytorch: encrypted ZIP entry '{}' is not supported",
            entry.name
        ));
    }
    read_entry_bounded(archive, entry.index, limit, label).map(Some)
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let bytes = digest.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/* ------------------------------------------------------------------------- */
/* Bounded pickle virtual machine                                             */
/* ------------------------------------------------------------------------- */

#[derive(Clone)]
struct GlobalRef {
    module: String,
    name: String,
}

#[derive(Clone)]
struct ReduceObject {
    callable: PVal,
    args: PVal,
    state: Option<PVal>,
}

#[derive(Clone)]
enum PVal {
    None,
    Bool(bool),
    Int(i128),
    Float,
    Str(Rc<str>),
    Bytes(usize),
    Tuple(Rc<Vec<PVal>>),
    List(Rc<RefCell<Vec<PVal>>>),
    Dict(Rc<RefCell<Vec<(PVal, PVal)>>>),
    Set(Rc<RefCell<Vec<PVal>>>),
    Global(Rc<GlobalRef>),
    Reduce(Rc<RefCell<ReduceObject>>),
    PersistentId(Rc<PVal>),
    Unknown,
}

enum StackEntry {
    Val(PVal),
    Mark,
}

struct PickleVm<'a> {
    bytes: &'a [u8],
    pos: usize,
    stack: Vec<StackEntry>,
    memo: HashMap<usize, PVal>,
    memo_next: usize,
    protocol: Option<u8>,
    steps: usize,
    string_bytes: usize,
    items: usize,
}

impl<'a> PickleVm<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            stack: Vec::new(),
            memo: HashMap::new(),
            memo_next: 0,
            protocol: None,
            steps: 0,
            string_bytes: 0,
            items: 0,
        }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let Some(byte) = self.bytes.get(self.pos).copied() else {
            return Err("pytorch: truncated pickle stream".to_string());
        };
        self.pos = self
            .pos
            .checked_add(1)
            .ok_or_else(|| "pytorch: pickle position overflow".to_string())?;
        Ok(byte)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "pytorch: pickle slice offset overflow".to_string())?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "pytorch: truncated pickle data".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u16_le(&mut self) -> Result<u16, String> {
        let bytes = self.read_slice(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32_le(&mut self) -> Result<u32, String> {
        let bytes = self.read_slice(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64_le(&mut self) -> Result<u64, String> {
        let bytes = self.read_slice(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_line(&mut self) -> Result<&'a [u8], String> {
        let remaining = self
            .bytes
            .get(self.pos..)
            .ok_or_else(|| "pytorch: truncated pickle line".to_string())?;
        let Some(relative) = remaining.iter().position(|byte| *byte == b'\n') else {
            return Err("pytorch: unterminated pickle line".to_string());
        };
        if relative > MAX_PICKLE_STRING {
            return Err("pytorch: pickle line too long".to_string());
        }
        let mut line = remaining
            .get(..relative)
            .ok_or_else(|| "pytorch: truncated pickle line".to_string())?;
        if line.last() == Some(&b'\r') {
            line = line.get(..line.len().saturating_sub(1)).unwrap_or(line);
        }
        self.pos = self
            .pos
            .checked_add(relative)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| "pytorch: pickle position overflow".to_string())?;
        Ok(line)
    }

    fn push_val(&mut self, value: PVal) -> Result<(), String> {
        if self.stack.len() >= MAX_PICKLE_STACK {
            return Err(format!(
                "pytorch: pickle stack exceeds limit {MAX_PICKLE_STACK}"
            ));
        }
        self.stack.push(StackEntry::Val(value));
        Ok(())
    }

    fn push_mark(&mut self) -> Result<(), String> {
        if self.stack.len() >= MAX_PICKLE_STACK {
            return Err(format!(
                "pytorch: pickle stack exceeds limit {MAX_PICKLE_STACK}"
            ));
        }
        self.stack.push(StackEntry::Mark);
        Ok(())
    }

    fn pop_val(&mut self) -> Result<PVal, String> {
        match self.stack.pop() {
            Some(StackEntry::Val(value)) => Ok(value),
            Some(StackEntry::Mark) => Err("pytorch: unexpected pickle mark".to_string()),
            None => Err("pytorch: pickle stack underflow".to_string()),
        }
    }

    fn pop_mark_items(&mut self) -> Result<Vec<PVal>, String> {
        let mut items = Vec::new();
        loop {
            match self.stack.pop() {
                Some(StackEntry::Val(value)) => {
                    if items.len() >= MAX_PICKLE_STACK {
                        return Err("pytorch: pickle mark item limit exceeded".to_string());
                    }
                    items.push(value);
                }
                Some(StackEntry::Mark) => {
                    items.reverse();
                    return Ok(items);
                }
                None => return Err("pytorch: pickle mark missing".to_string()),
            }
        }
    }

    fn top_value(&self) -> Result<PVal, String> {
        match self.stack.last() {
            Some(StackEntry::Val(value)) => Ok(value.clone()),
            Some(StackEntry::Mark) => Err("pytorch: top of pickle stack is a mark".to_string()),
            None => Err("pytorch: pickle stack is empty".to_string()),
        }
    }

    fn charge_items(&mut self, count: usize) -> Result<(), String> {
        self.items = self
            .items
            .checked_add(count)
            .ok_or_else(|| "pytorch: pickle item count overflow".to_string())?;
        if self.items > MAX_PICKLE_ITEMS_TOTAL {
            return Err(format!(
                "pytorch: pickle container items exceed limit {MAX_PICKLE_ITEMS_TOTAL}"
            ));
        }
        Ok(())
    }

    fn make_string(&mut self, bytes: &[u8]) -> Result<PVal, String> {
        if bytes.len() > MAX_PICKLE_STRING {
            return Err(format!(
                "pytorch: pickle string exceeds limit {MAX_PICKLE_STRING} bytes"
            ));
        }
        self.string_bytes = self
            .string_bytes
            .checked_add(bytes.len())
            .ok_or_else(|| "pytorch: pickle string budget overflow".to_string())?;
        if self.string_bytes > MAX_PICKLE_STRINGS_TOTAL {
            return Err(format!(
                "pytorch: pickle strings exceed limit {MAX_PICKLE_STRINGS_TOTAL} bytes"
            ));
        }
        Ok(PVal::Str(Rc::from(
            String::from_utf8_lossy(bytes).into_owned(),
        )))
    }

    fn memo_get(&self, index: usize) -> Result<PVal, String> {
        self.memo
            .get(&index)
            .cloned()
            .ok_or_else(|| format!("pytorch: pickle memo index {index} is missing"))
    }

    fn memo_put(&mut self, index: usize, value: PVal) -> Result<(), String> {
        if index >= MAX_PICKLE_MEMO {
            return Err(format!(
                "pytorch: pickle memo index {index} exceeds limit {MAX_PICKLE_MEMO}"
            ));
        }
        self.memo.insert(index, value);
        self.memo_next = self.memo_next.max(index.saturating_add(1));
        Ok(())
    }

    fn run(mut self) -> Result<(Option<u8>, PVal), String> {
        if self.bytes.is_empty() {
            return Err("pytorch: empty data.pkl".to_string());
        }
        let mut stopped = false;
        while self.pos < self.bytes.len() {
            self.steps = self
                .steps
                .checked_add(1)
                .ok_or_else(|| "pytorch: pickle step counter overflow".to_string())?;
            if self.steps > MAX_PICKLE_OPS {
                return Err(format!(
                    "pytorch: pickle opcode count exceeds limit {MAX_PICKLE_OPS}"
                ));
            }
            let opcode = self.read_u8()?;
            match opcode {
                0x80 => {
                    let protocol = self.read_u8()?;
                    self.protocol = Some(protocol);
                }
                0x95 => {
                    let length = self.read_u64_le()?;
                    let remaining = self.bytes.len().saturating_sub(self.pos) as u64;
                    if length > remaining {
                        return Err("pytorch: pickle frame exceeds remaining input".to_string());
                    }
                }
                b'.' => {
                    stopped = true;
                    break;
                }
                b'N' => self.push_val(PVal::None)?,
                0x88 => self.push_val(PVal::Bool(true))?,
                0x89 => self.push_val(PVal::Bool(false))?,
                b'J' => {
                    let value = self.read_u32_le()? as i32;
                    self.push_val(PVal::Int(i128::from(value)))?;
                }
                b'K' => {
                    let value = self.read_u8()?;
                    self.push_val(PVal::Int(i128::from(value)))?;
                }
                b'M' => {
                    let value = self.read_u16_le()?;
                    self.push_val(PVal::Int(i128::from(value)))?;
                }
                0x8a => {
                    let length = self.read_u8()? as usize;
                    let bytes = self.read_slice(length)?;
                    let value = match int_from_twos_complement(bytes) {
                        Some(value) => PVal::Int(value),
                        None => PVal::Unknown,
                    };
                    self.push_val(value)?;
                }
                0x8b => {
                    let length = self.read_u32_le()? as i32;
                    if length < 0 {
                        return Err("pytorch: negative LONG4 length".to_string());
                    }
                    let length = usize::try_from(length)
                        .map_err(|_| "pytorch: LONG4 length overflow".to_string())?;
                    if length > MAX_PICKLE_STRING {
                        return Err("pytorch: LONG4 value too large".to_string());
                    }
                    let bytes = self.read_slice(length)?;
                    let value = match int_from_twos_complement(bytes) {
                        Some(value) => PVal::Int(value),
                        None => PVal::Unknown,
                    };
                    self.push_val(value)?;
                }
                b'I' => {
                    let line = self.read_line()?;
                    let value = parse_int_line(line, false)?;
                    self.push_val(value)?;
                }
                b'L' => {
                    let line = self.read_line()?;
                    let value = parse_int_line(line, true)?;
                    self.push_val(value)?;
                }
                b'F' => {
                    let line = self.read_line()?;
                    let text = String::from_utf8_lossy(line);
                    let value = if text.trim().parse::<f64>().is_ok() {
                        PVal::Float
                    } else {
                        PVal::Unknown
                    };
                    self.push_val(value)?;
                }
                b'G' => {
                    let bytes = self.read_slice(8)?;
                    let mut array = [0u8; 8];
                    array.copy_from_slice(bytes);
                    self.push_val(PVal::Float)?;
                }
                b'S' => {
                    let line = self.read_line()?;
                    let text = parse_quoted_python_string(line)?;
                    let value = self.make_string(text.as_bytes())?;
                    self.push_val(value)?;
                }
                b'T' => {
                    let length = self.read_u32_le()? as i32;
                    if length < 0 {
                        return Err("pytorch: negative BINSTRING length".to_string());
                    }
                    let length = length as usize;
                    if length > MAX_PICKLE_STRING {
                        return Err("pytorch: pickle BINSTRING too long".to_string());
                    }
                    let bytes = self.read_slice(length)?;
                    let value = self.make_string(bytes)?;
                    self.push_val(value)?;
                }
                b'U' => {
                    let length = self.read_u8()? as usize;
                    let bytes = self.read_slice(length)?;
                    let value = self.make_string(bytes)?;
                    self.push_val(value)?;
                }
                b'V' => {
                    let line = self.read_line()?;
                    let decoded = decode_unicode_escape(line);
                    let value = self.make_string(decoded.as_bytes())?;
                    self.push_val(value)?;
                }
                b'X' => {
                    let length = self.read_u32_le()? as usize;
                    if length > MAX_PICKLE_STRING {
                        return Err("pytorch: pickle BINUNICODE too long".to_string());
                    }
                    let bytes = self.read_slice(length)?;
                    let value = self.make_string(bytes)?;
                    self.push_val(value)?;
                }
                0x8d => {
                    let length = self.read_u64_le()?;
                    let length = usize::try_from(length)
                        .map_err(|_| "pytorch: BINUNICODE8 length overflow".to_string())?;
                    if length > MAX_PICKLE_STRING {
                        return Err("pytorch: pickle BINUNICODE8 too long".to_string());
                    }
                    let bytes = self.read_slice(length)?;
                    let value = self.make_string(bytes)?;
                    self.push_val(value)?;
                }
                0x8c => {
                    let length = self.read_u8()? as usize;
                    let bytes = self.read_slice(length)?;
                    let value = self.make_string(bytes)?;
                    self.push_val(value)?;
                }
                b'B' => {
                    let length = self.read_u32_le()? as usize;
                    let bytes = self.read_slice(length)?;
                    self.push_val(PVal::Bytes(bytes.len()))?;
                }
                b'C' => {
                    let length = self.read_u8()? as usize;
                    let bytes = self.read_slice(length)?;
                    self.push_val(PVal::Bytes(bytes.len()))?;
                }
                0x8e => {
                    let length = self.read_u64_le()?;
                    let length = usize::try_from(length)
                        .map_err(|_| "pytorch: BINBYTES8 length overflow".to_string())?;
                    let bytes = self.read_slice(length)?;
                    self.push_val(PVal::Bytes(bytes.len()))?;
                }
                0x96 => {
                    let length = self.read_u64_le()?;
                    let length = usize::try_from(length)
                        .map_err(|_| "pytorch: BYTEARRAY8 length overflow".to_string())?;
                    let bytes = self.read_slice(length)?;
                    self.push_val(PVal::Bytes(bytes.len()))?;
                }
                b'c' => {
                    let module_line = self.read_line()?;
                    let name_line = self.read_line()?;
                    let module = String::from_utf8_lossy(module_line).into_owned();
                    let name = String::from_utf8_lossy(name_line).into_owned();
                    self.push_val(PVal::Global(Rc::new(GlobalRef { module, name })))?;
                }
                0x93 => {
                    let name = self.pop_val()?;
                    let module = self.pop_val()?;
                    let (PVal::Str(module), PVal::Str(name)) = (module, name) else {
                        return Err(
                            "pytorch: STACK_GLOBAL requires two string operands".to_string()
                        );
                    };
                    self.push_val(PVal::Global(Rc::new(GlobalRef {
                        module: module.to_string(),
                        name: name.to_string(),
                    })))?;
                }
                b'R' => {
                    let args = self.pop_val()?;
                    let callable = self.pop_val()?;
                    if !matches!(args, PVal::Tuple(_)) {
                        return Err("pytorch: pickle REDUCE expects tuple arguments".to_string());
                    }
                    let value = make_reduce_value(callable, args, None);
                    self.push_val(value)?;
                }
                0x81 => {
                    let args = self.pop_val()?;
                    let callable = self.pop_val()?;
                    if !matches!(args, PVal::Tuple(_)) {
                        return Err("pytorch: pickle NEWOBJ expects tuple arguments".to_string());
                    }
                    self.push_val(PVal::Reduce(Rc::new(RefCell::new(ReduceObject {
                        callable,
                        args,
                        state: None,
                    }))))?;
                }
                0x92 => {
                    let kwargs = self.pop_val()?;
                    let args = self.pop_val()?;
                    let callable = self.pop_val()?;
                    if !matches!(args, PVal::Tuple(_)) {
                        return Err("pytorch: pickle NEWOBJ_EX expects tuple arguments".to_string());
                    }
                    self.push_val(PVal::Reduce(Rc::new(RefCell::new(ReduceObject {
                        callable,
                        args,
                        state: Some(kwargs),
                    }))))?;
                }
                b'o' => {
                    let class_line = self.read_line()?;
                    let class_name = String::from_utf8_lossy(class_line).into_owned();
                    let items = self.pop_mark_items()?;
                    self.charge_items(items.len())?;
                    self.push_val(PVal::Reduce(Rc::new(RefCell::new(ReduceObject {
                        callable: PVal::Global(Rc::new(GlobalRef {
                            module: String::new(),
                            name: class_name,
                        })),
                        args: PVal::Tuple(Rc::new(items)),
                        state: None,
                    }))))?;
                }
                b'i' => {
                    let module_line = self.read_line()?;
                    let name_line = self.read_line()?;
                    let module = String::from_utf8_lossy(module_line).into_owned();
                    let name = String::from_utf8_lossy(name_line).into_owned();
                    let items = self.pop_mark_items()?;
                    self.charge_items(items.len())?;
                    self.push_val(PVal::Reduce(Rc::new(RefCell::new(ReduceObject {
                        callable: PVal::Global(Rc::new(GlobalRef { module, name })),
                        args: PVal::Tuple(Rc::new(items)),
                        state: None,
                    }))))?;
                }
                b'b' => {
                    let state = self.pop_val()?;
                    let object = self.pop_val()?;
                    if let PVal::Reduce(reduce) = &object
                        && let Ok(mut borrow) = reduce.try_borrow_mut()
                    {
                        borrow.state = Some(state);
                    }
                    self.push_val(object)?;
                }
                b't' => {
                    let items = self.pop_mark_items()?;
                    self.charge_items(items.len())?;
                    self.push_val(PVal::Tuple(Rc::new(items)))?;
                }
                0x85 => {
                    let first = self.pop_val()?;
                    self.charge_items(1)?;
                    self.push_val(PVal::Tuple(Rc::new(vec![first])))?;
                }
                0x86 => {
                    let second = self.pop_val()?;
                    let first = self.pop_val()?;
                    self.charge_items(2)?;
                    self.push_val(PVal::Tuple(Rc::new(vec![first, second])))?;
                }
                0x87 => {
                    let third = self.pop_val()?;
                    let second = self.pop_val()?;
                    let first = self.pop_val()?;
                    self.charge_items(3)?;
                    self.push_val(PVal::Tuple(Rc::new(vec![first, second, third])))?;
                }
                b')' => self.push_val(PVal::Tuple(Rc::new(Vec::new())))?,
                b'l' => {
                    let items = self.pop_mark_items()?;
                    self.charge_items(items.len())?;
                    self.push_val(PVal::List(Rc::new(RefCell::new(items))))?;
                }
                b']' => self.push_val(PVal::List(Rc::new(RefCell::new(Vec::new()))))?,
                b'a' => {
                    let item = self.pop_val()?;
                    let container = self.pop_val()?;
                    if let PVal::List(list) = &container {
                        self.charge_items(1)?;
                        {
                            let mut borrow = list
                                .try_borrow_mut()
                                .map_err(|_| "pytorch: pickle list borrow failed".to_string())?;
                            borrow.push(item);
                        }
                        self.push_val(container)?;
                    } else {
                        return Err("pytorch: APPEND target is not a list".to_string());
                    }
                }
                b'e' => {
                    let items = self.pop_mark_items()?;
                    let container = self.pop_val()?;
                    if let PVal::List(list) = &container {
                        self.charge_items(items.len())?;
                        {
                            let mut borrow = list
                                .try_borrow_mut()
                                .map_err(|_| "pytorch: pickle list borrow failed".to_string())?;
                            borrow.extend(items);
                        }
                        self.push_val(container)?;
                    } else {
                        return Err("pytorch: APPENDS target is not a list".to_string());
                    }
                }
                b'd' => {
                    let raw = self.pop_mark_items()?;
                    if !raw.len().is_multiple_of(2) {
                        return Err("pytorch: DICT has an odd item count".to_string());
                    }
                    self.charge_items(raw.len())?;
                    let mut pairs: Vec<(PVal, PVal)> = Vec::new();
                    let mut iter = raw.into_iter();
                    while let Some(key) = iter.next() {
                        let Some(value) = iter.next() else {
                            return Err("pytorch: malformed DICT entries".to_string());
                        };
                        dict_insert(&mut pairs, key, value);
                    }
                    self.push_val(PVal::Dict(Rc::new(RefCell::new(pairs))))?;
                }
                b'}' => self.push_val(PVal::Dict(Rc::new(RefCell::new(Vec::new()))))?,
                b's' => {
                    let value = self.pop_val()?;
                    let key = self.pop_val()?;
                    let container = self.pop_val()?;
                    if let PVal::Dict(dict) = &container {
                        self.charge_items(1)?;
                        {
                            let mut borrow = dict
                                .try_borrow_mut()
                                .map_err(|_| "pytorch: pickle dict borrow failed".to_string())?;
                            dict_insert(&mut borrow, key, value);
                        }
                        self.push_val(container)?;
                    } else {
                        return Err("pytorch: SETITEM target is not a dict".to_string());
                    }
                }
                b'u' => {
                    let raw = self.pop_mark_items()?;
                    if !raw.len().is_multiple_of(2) {
                        return Err("pytorch: SETITEMS has an odd item count".to_string());
                    }
                    let container = self.pop_val()?;
                    if let PVal::Dict(dict) = &container {
                        self.charge_items(raw.len())?;
                        {
                            let mut borrow = dict
                                .try_borrow_mut()
                                .map_err(|_| "pytorch: pickle dict borrow failed".to_string())?;
                            let mut iter = raw.into_iter();
                            while let (Some(key), Some(value)) = (iter.next(), iter.next()) {
                                dict_insert(&mut borrow, key, value);
                            }
                        }
                        self.push_val(container)?;
                    } else {
                        return Err("pytorch: SETITEMS target is not a dict".to_string());
                    }
                }
                0x8f => self.push_val(PVal::Set(Rc::new(RefCell::new(Vec::new()))))?,
                0x90 => {
                    let items = self.pop_mark_items()?;
                    let container = self.pop_val()?;
                    if let PVal::Set(set) = &container {
                        self.charge_items(items.len())?;
                        {
                            let mut borrow = set
                                .try_borrow_mut()
                                .map_err(|_| "pytorch: pickle set borrow failed".to_string())?;
                            borrow.extend(items);
                        }
                        self.push_val(container)?;
                    } else {
                        return Err("pytorch: ADDITEMS target is not a set".to_string());
                    }
                }
                0x91 => {
                    let items = self.pop_mark_items()?;
                    self.charge_items(items.len())?;
                    self.push_val(PVal::Set(Rc::new(RefCell::new(items))))?;
                }
                b'(' => self.push_mark()?,
                b'0' => {
                    let _ = self.pop_val()?;
                }
                b'1' => {
                    let _ = self.pop_mark_items()?;
                }
                b'2' => {
                    let value = self.top_value()?;
                    self.push_val(value)?;
                }
                b'g' => {
                    let line = self.read_line()?;
                    let index = parse_memo_index(line)?;
                    let value = self.memo_get(index)?;
                    self.push_val(value)?;
                }
                b'h' => {
                    let index = usize::from(self.read_u8()?);
                    let value = self.memo_get(index)?;
                    self.push_val(value)?;
                }
                b'j' => {
                    let index = self.read_u32_le()? as usize;
                    let value = self.memo_get(index)?;
                    self.push_val(value)?;
                }
                b'p' => {
                    let line = self.read_line()?;
                    let index = parse_memo_index(line)?;
                    let value = self.top_value()?;
                    self.memo_put(index, value)?;
                }
                b'q' => {
                    let index = usize::from(self.read_u8()?);
                    let value = self.top_value()?;
                    self.memo_put(index, value)?;
                }
                b'r' => {
                    let index = self.read_u32_le()? as usize;
                    let value = self.top_value()?;
                    self.memo_put(index, value)?;
                }
                0x94 => {
                    let index = self.memo_next;
                    let value = self.top_value()?;
                    self.memo_put(index, value)?;
                }
                b'P' => {
                    let line = self.read_line()?;
                    let text = String::from_utf8_lossy(line).into_owned();
                    self.push_val(PVal::PersistentId(Rc::new(PVal::Str(Rc::from(text)))))?;
                }
                b'Q' => {
                    let value = self.pop_val()?;
                    self.push_val(PVal::PersistentId(Rc::new(value)))?;
                }
                0x82 => {
                    let _ = self.read_u8()?;
                    self.push_val(PVal::Unknown)?;
                }
                0x83 => {
                    let _ = self.read_u16_le()?;
                    self.push_val(PVal::Unknown)?;
                }
                0x84 => {
                    let _ = self.read_u32_le()?;
                    self.push_val(PVal::Unknown)?;
                }
                0x97 | 0x98 => {
                    return Err("pytorch: out-of-band pickle buffers are not supported".to_string());
                }
                other => {
                    return Err(format!(
                        "pytorch: unsupported pickle opcode 0x{other:02x} at offset {}",
                        self.pos.saturating_sub(1)
                    ));
                }
            }
        }
        if !stopped {
            return Err("pytorch: truncated pickle stream (missing STOP)".to_string());
        }
        if self.stack.len() != 1 {
            return Err("pytorch: pickle stack has leftover values".to_string());
        }
        match self.stack.pop() {
            Some(StackEntry::Val(root)) => Ok((self.protocol, root)),
            _ => Err("pytorch: pickle root value is missing".to_string()),
        }
    }
}

fn parse_pickle_program(bytes: &[u8]) -> Result<(Option<u8>, PVal), String> {
    PickleVm::new(bytes).run()
}

/// Reducer calls are symbolic and never executed. Mapping containers such as
/// `collections.OrderedDict` / `defaultdict` are materialized as plain
/// key/value maps so later SETITEM/SETITEMS opcodes and named tensor paths work
/// as they do in real checkpoints.
fn make_reduce_value(callable: PVal, args: PVal, state: Option<PVal>) -> PVal {
    if let Some((module, name)) = global_name(&callable)
        && matches!(module, "collections" | "__collections")
        && matches!(name, "OrderedDict" | "defaultdict")
    {
        let mut pairs = Vec::new();
        if let PVal::Tuple(items) = &args
            && name == "OrderedDict"
            && items.len() == 1
            && let Some(first) = items.first()
        {
            let extracted = match first {
                PVal::List(list) => list
                    .try_borrow()
                    .ok()
                    .and_then(|borrow| pairs_from_items(&borrow)),
                PVal::Tuple(tuple) => pairs_from_items(tuple),
                PVal::Dict(dict) => dict.try_borrow().ok().map(|b| b.clone()),
                _ => None,
            };
            if let Some(extracted) = extracted {
                pairs = extracted;
            }
        }
        return PVal::Dict(Rc::new(RefCell::new(pairs)));
    }
    PVal::Reduce(Rc::new(RefCell::new(ReduceObject {
        callable,
        args,
        state,
    })))
}

fn int_from_twos_complement(bytes: &[u8]) -> Option<i128> {
    if bytes.is_empty() {
        return Some(0);
    }
    if bytes.len() > 16 {
        return None;
    }
    let negative = bytes.last().map(|byte| byte & 0x80 != 0).unwrap_or(false);
    let mut raw: u128 = if negative { u128::MAX } else { 0 };
    for byte in bytes.iter().rev() {
        raw = (raw << 8) | u128::from(*byte);
    }
    Some(raw as i128)
}

fn parse_int_line(line: &[u8], strip_long_suffix: bool) -> Result<PVal, String> {
    let text = String::from_utf8_lossy(line);
    let mut token = text.trim();
    if strip_long_suffix && let Some(stripped) = token.strip_suffix('L') {
        token = stripped;
    }
    if token == "01" {
        return Ok(PVal::Bool(true));
    }
    if token == "00" {
        return Ok(PVal::Bool(false));
    }
    if let Ok(value) = token.parse::<i128>() {
        return Ok(PVal::Int(value));
    }
    let digits = token
        .strip_prefix('-')
        .or_else(|| token.strip_prefix('+'))
        .unwrap_or(token);
    if !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()) {
        return Ok(PVal::Unknown);
    }
    Err("pytorch: invalid integer literal in pickle".to_string())
}

fn parse_memo_index(line: &[u8]) -> Result<usize, String> {
    let text = String::from_utf8_lossy(line);
    text.trim()
        .parse::<usize>()
        .map_err(|_| "pytorch: invalid pickle memo index".to_string())
}

fn is_python_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_quoted_python_string(line: &[u8]) -> Result<String, String> {
    let trimmed = line;
    if trimmed.len() < 2 {
        return Err("pytorch: invalid STRING literal".to_string());
    }
    let quote = trimmed[0];
    if (quote != b'\'' && quote != b'"') || trimmed[trimmed.len() - 1] != quote {
        return Err("pytorch: invalid STRING quote".to_string());
    }
    let body = trimmed
        .get(1..trimmed.len() - 1)
        .ok_or_else(|| "pytorch: invalid STRING literal".to_string())?;
    let mut out = String::new();
    let mut index = 0usize;
    while index < body.len() {
        let byte = body[index];
        if byte != b'\\' {
            out.push(char::from(byte));
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escape) = body.get(index) else {
            return Err("pytorch: truncated STRING escape".to_string());
        };
        index += 1;
        match escape {
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'\\' => out.push('\\'),
            b'\'' => out.push('\''),
            b'"' => out.push('"'),
            b'x' => {
                let high = body.get(index).and_then(|value| is_python_hex(*value));
                let low = body
                    .get(index.saturating_add(1))
                    .and_then(|value| is_python_hex(*value));
                match (high, low) {
                    (Some(high), Some(low)) => {
                        out.push(char::from((high << 4) | low));
                        index += 2;
                    }
                    _ => return Err("pytorch: invalid STRING hex escape".to_string()),
                }
            }
            other => out.push(char::from(other)),
        }
    }
    Ok(out)
}

fn decode_unicode_escape(line: &[u8]) -> String {
    let mut out = String::new();
    let mut index = 0usize;
    while index < line.len() {
        let byte = line[index];
        if byte != b'\\' {
            out.push(char::from(byte));
            index += 1;
            continue;
        }
        index += 1;
        let Some(&escape) = line.get(index) else {
            out.push('\\');
            break;
        };
        match escape {
            b'u' => {
                if let Some(digits) = line.get(index + 1..index + 5)
                    && let Ok(text) = std::str::from_utf8(digits)
                    && let Ok(code) = u32::from_str_radix(text, 16)
                {
                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    index += 5;
                    continue;
                }
                out.push('u');
                index += 1;
            }
            b'\\' => {
                out.push('\\');
                index += 1;
            }
            b'n' => {
                out.push('\n');
                index += 1;
            }
            b'r' => {
                out.push('\r');
                index += 1;
            }
            b't' => {
                out.push('\t');
                index += 1;
            }
            other => {
                out.push(char::from(other));
                index += 1;
            }
        }
    }
    out
}

fn pval_key_equal(left: &PVal, right: &PVal) -> bool {
    match (left, right) {
        (PVal::None, PVal::None) => true,
        (PVal::Bool(a), PVal::Bool(b)) => a == b,
        (PVal::Int(a), PVal::Int(b)) => a == b,
        (PVal::Str(a), PVal::Str(b)) => a == b,
        (PVal::Bytes(a), PVal::Bytes(b)) => a == b,
        (PVal::Tuple(a), PVal::Tuple(b)) => Rc::ptr_eq(a, b),
        (PVal::List(a), PVal::List(b)) => Rc::ptr_eq(a, b),
        (PVal::Dict(a), PVal::Dict(b)) => Rc::ptr_eq(a, b),
        (PVal::Global(a), PVal::Global(b)) => {
            Rc::ptr_eq(a, b) || (a.module == b.module && a.name == b.name)
        }
        _ => false,
    }
}

fn dict_insert(entries: &mut Vec<(PVal, PVal)>, key: PVal, value: PVal) {
    for (existing_key, existing_value) in entries.iter_mut() {
        if pval_key_equal(existing_key, &key) {
            *existing_value = value;
            return;
        }
    }
    entries.push((key, value));
}

/* ------------------------------------------------------------------------- */
/* Metadata extraction                                                        */
/* ------------------------------------------------------------------------- */

#[derive(Default, Clone)]
struct TensorInfo {
    storage_key: Option<String>,
    storage_type: Option<String>,
    dtype: Option<String>,
    shape: Option<Vec<u64>>,
    numel: Option<u64>,
    stride: Option<Vec<i64>>,
    storage_offset: Option<u64>,
    requires_grad: Option<bool>,
}

#[derive(Default, Clone)]
struct StorageInfo {
    storage_type: Option<String>,
    dtype: Option<String>,
    location: Option<String>,
    numel: Option<u64>,
}

#[derive(Default)]
struct Extractor {
    tensors: BTreeMap<String, TensorInfo>,
    storages: BTreeMap<String, StorageInfo>,
    active: HashSet<usize>,
    nodes: usize,
    truncated: bool,
}

impl Extractor {
    fn enter(&mut self, id: usize) -> bool {
        if !self.active.insert(id) {
            self.truncated = true;
            return false;
        }
        true
    }

    fn leave(&mut self, id: usize) {
        self.active.remove(&id);
    }

    fn record_storage_value(&mut self, value: &PVal) -> Option<(String, StorageInfo)> {
        let (key, info) = parse_storage_value(value)?;
        if !self.storages.contains_key(&key) && self.storages.len() >= MAX_STORAGES {
            self.truncated = true;
            return Some((key, info));
        }
        let entry = self.storages.entry(key.clone()).or_default();
        if entry.storage_type.is_none() {
            entry.storage_type = info.storage_type.clone();
        }
        if entry.dtype.is_none() {
            entry.dtype = info.dtype.clone();
        }
        if entry.location.is_none() {
            entry.location = info.location.clone();
        }
        if entry.numel.is_none() {
            entry.numel = info.numel;
        }
        Some((key, info))
    }

    fn walk(&mut self, value: &PVal, path: &str, depth: usize) {
        if self.truncated {
            return;
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_TRAVERSAL_NODES || depth > MAX_TRAVERSAL_DEPTH {
            self.truncated = true;
            return;
        }
        match value {
            PVal::PersistentId(inner) => {
                let _ = self.record_storage_value(inner);
            }
            PVal::Reduce(reduce) => {
                let id = Rc::as_ptr(reduce) as usize;
                if !self.enter(id) {
                    return;
                }
                let (callable, args, state) = match reduce.try_borrow() {
                    Ok(borrow) => (
                        borrow.callable.clone(),
                        borrow.args.clone(),
                        borrow.state.clone(),
                    ),
                    Err(_) => {
                        self.truncated = true;
                        self.leave(id);
                        return;
                    }
                };
                if let Some(info) = self.tensor_from_reduce(&callable, &args, 0) {
                    let key = if path.is_empty() {
                        "$".to_string()
                    } else {
                        path.to_string()
                    };
                    if !self.tensors.contains_key(&key) && self.tensors.len() >= MAX_TENSORS {
                        self.truncated = true;
                        self.leave(id);
                        return;
                    }
                    self.tensors.insert(key, info);
                    self.leave(id);
                    return;
                }
                if let Some(entries) = ordered_mapping_entries(&callable, state.as_ref()) {
                    for (index, (key, item)) in entries.iter().enumerate() {
                        let child = dict_child_path(path, key, index);
                        self.walk(item, &child, depth.saturating_add(1));
                        if self.truncated {
                            break;
                        }
                    }
                    self.leave(id);
                    return;
                }
                if let PVal::Tuple(items) = &args {
                    for index in 0..items.len() {
                        if let Some(item) = items.get(index) {
                            let child = join_args(path, index);
                            self.walk(item, &child, depth.saturating_add(1));
                            if self.truncated {
                                break;
                            }
                        }
                    }
                } else {
                    let child = join_field(path, "args");
                    self.walk(&args, &child, depth.saturating_add(1));
                }
                if let Some(state) = &state {
                    let child = join_field(path, "state");
                    self.walk(state, &child, depth.saturating_add(1));
                }
                self.leave(id);
            }
            PVal::Dict(dict) => {
                let id = Rc::as_ptr(dict) as usize;
                if !self.enter(id) {
                    return;
                }
                let entries = match dict.try_borrow() {
                    Ok(borrow) => borrow.clone(),
                    Err(_) => {
                        self.truncated = true;
                        self.leave(id);
                        return;
                    }
                };
                for (index, (key, item)) in entries.iter().enumerate() {
                    let child = dict_child_path(path, key, index);
                    self.walk(item, &child, depth.saturating_add(1));
                    if self.truncated {
                        break;
                    }
                }
                self.leave(id);
            }
            PVal::List(list) => {
                let id = Rc::as_ptr(list) as usize;
                if !self.enter(id) {
                    return;
                }
                let items = match list.try_borrow() {
                    Ok(borrow) => borrow.clone(),
                    Err(_) => {
                        self.truncated = true;
                        self.leave(id);
                        return;
                    }
                };
                for (index, item) in items.iter().enumerate() {
                    let child = join_index(path, index);
                    self.walk(item, &child, depth.saturating_add(1));
                    if self.truncated {
                        break;
                    }
                }
                self.leave(id);
            }
            PVal::Set(set) => {
                let id = Rc::as_ptr(set) as usize;
                if !self.enter(id) {
                    return;
                }
                let items = match set.try_borrow() {
                    Ok(borrow) => borrow.clone(),
                    Err(_) => {
                        self.truncated = true;
                        self.leave(id);
                        return;
                    }
                };
                for (index, item) in items.iter().enumerate() {
                    let child = join_index(path, index);
                    self.walk(item, &child, depth.saturating_add(1));
                    if self.truncated {
                        break;
                    }
                }
                self.leave(id);
            }
            PVal::Tuple(items) => {
                let id = Rc::as_ptr(items) as usize;
                if !self.enter(id) {
                    return;
                }
                for index in 0..items.len() {
                    if let Some(item) = items.get(index) {
                        let child = join_index(path, index);
                        self.walk(item, &child, depth.saturating_add(1));
                        if self.truncated {
                            break;
                        }
                    }
                }
                self.leave(id);
            }
            _ => {}
        }
    }

    fn tensor_from_reduce(
        &mut self,
        callable: &PVal,
        args: &PVal,
        depth: usize,
    ) -> Option<TensorInfo> {
        if depth > 8 {
            return None;
        }
        let (module, name) = global_name(callable)?;
        if module == "torch._utils"
            && matches!(name, "_rebuild_parameter" | "_rebuild_parameter_with_state")
        {
            let data = seq_get(args, 0)?;
            let mut info = match &data {
                PVal::Reduce(reduce) => {
                    let (inner_callable, inner_args) = match reduce.try_borrow() {
                        Ok(borrow) => (borrow.callable.clone(), borrow.args.clone()),
                        Err(_) => return None,
                    };
                    self.tensor_from_reduce(&inner_callable, &inner_args, depth.saturating_add(1))?
                }
                _ => return None,
            };
            if let Some(flag) = seq_get(args, 1).and_then(|value| bool_of(&value)) {
                info.requires_grad = Some(flag);
            }
            return Some(info);
        }
        if module == "torch._tensor" && name == "_rebuild_from_type_v2" {
            let func = seq_get(args, 0)?;
            let (func_module, func_name) = global_name(&func)?;
            if func_module == "torch._utils" && is_rebuild_tensor_name(func_name) {
                let inner_args = seq_get(args, 2)?;
                return self.tensor_from_rebuild(&inner_args);
            }
            return None;
        }
        if module == "torch._utils" && is_rebuild_tensor_name(name) {
            return self.tensor_from_rebuild(args);
        }
        None
    }

    fn tensor_from_rebuild(&mut self, args: &PVal) -> Option<TensorInfo> {
        let storage_arg = seq_get(args, 0);
        let storage = storage_arg
            .as_ref()
            .and_then(|value| self.record_storage_value(value));
        let storage_key = storage.as_ref().map(|(key, _)| key.clone());
        let storage_type = storage
            .as_ref()
            .and_then(|(_, info)| info.storage_type.clone());
        let dtype = storage.as_ref().and_then(|(_, info)| info.dtype.clone());
        let storage_offset = seq_get(args, 1).and_then(|value| int_u64(&value));
        let shape = seq_get(args, 2).and_then(|value| int_seq_u64(&value, MAX_TENSOR_DIMS));
        let stride = seq_get(args, 3).and_then(|value| int_seq_i64(&value, MAX_TENSOR_DIMS));
        let requires_grad = seq_get(args, 4).and_then(|value| bool_of(&value));
        if storage_key.is_none() && shape.is_none() && dtype.is_none() {
            return None;
        }
        let numel = shape.as_ref().and_then(|dims| {
            let mut total: u64 = 1;
            for dim in dims {
                total = total.checked_mul(*dim)?;
            }
            Some(total)
        });
        Some(TensorInfo {
            storage_key,
            storage_type,
            dtype,
            shape,
            numel,
            stride,
            storage_offset,
            requires_grad,
        })
    }
}

fn global_name(value: &PVal) -> Option<(&str, &str)> {
    match value {
        PVal::Global(global) => Some((global.module.as_str(), global.name.as_str())),
        _ => None,
    }
}

fn is_rebuild_tensor_name(name: &str) -> bool {
    matches!(
        name,
        "_rebuild_tensor" | "_rebuild_tensor_v2" | "_rebuild_tensor_v3"
    )
}

fn ordered_mapping_entries(callable: &PVal, state: Option<&PVal>) -> Option<Vec<(PVal, PVal)>> {
    let (module, name) = global_name(callable)?;
    if name != "OrderedDict" || (module != "collections" && module != "__collections") {
        return None;
    }
    let state = state?;
    match state {
        PVal::Dict(dict) => match dict.try_borrow() {
            Ok(borrow) => Some(borrow.clone()),
            Err(_) => None,
        },
        PVal::List(list) => match list.try_borrow() {
            Ok(borrow) => pairs_from_items(&borrow),
            Err(_) => None,
        },
        PVal::Tuple(items) => pairs_from_items(items),
        _ => None,
    }
}

fn pairs_from_items(items: &[PVal]) -> Option<Vec<(PVal, PVal)>> {
    let mut pairs = Vec::new();
    for item in items {
        let (key, value) = match item {
            PVal::Tuple(pair) => {
                if pair.len() != 2 {
                    return None;
                }
                (pair.first()?.clone(), pair.get(1)?.clone())
            }
            PVal::List(pair) => {
                let borrow = pair.try_borrow().ok()?;
                if borrow.len() != 2 {
                    return None;
                }
                (borrow.first()?.clone(), borrow.get(1)?.clone())
            }
            _ => return None,
        };
        pairs.push((key, value));
    }
    Some(pairs)
}

fn seq_get(value: &PVal, index: usize) -> Option<PVal> {
    match value {
        PVal::Tuple(items) => items.get(index).cloned(),
        PVal::List(items) => match items.try_borrow() {
            Ok(borrow) => borrow.get(index).cloned(),
            Err(_) => None,
        },
        _ => None,
    }
}

fn bool_of(value: &PVal) -> Option<bool> {
    match value {
        PVal::Bool(flag) => Some(*flag),
        _ => None,
    }
}

fn int_u64(value: &PVal) -> Option<u64> {
    match value {
        PVal::Int(number) => u64::try_from(*number).ok(),
        _ => None,
    }
}

fn int_seq_u64(value: &PVal, max_len: usize) -> Option<Vec<u64>> {
    let mut out = Vec::new();
    match value {
        PVal::Tuple(items) => {
            if items.len() > max_len {
                return None;
            }
            for item in items.iter() {
                out.push(int_u64(item)?);
            }
            Some(out)
        }
        PVal::List(items) => {
            let borrow = items.try_borrow().ok()?;
            if borrow.len() > max_len {
                return None;
            }
            for item in borrow.iter() {
                out.push(int_u64(item)?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn int_seq_i64(value: &PVal, max_len: usize) -> Option<Vec<i64>> {
    let mut out = Vec::new();
    match value {
        PVal::Tuple(items) => {
            if items.len() > max_len {
                return None;
            }
            for item in items.iter() {
                let PVal::Int(number) = item else {
                    return None;
                };
                out.push(i64::try_from(*number).ok()?);
            }
            Some(out)
        }
        PVal::List(items) => {
            let borrow = items.try_borrow().ok()?;
            if borrow.len() > max_len {
                return None;
            }
            for item in borrow.iter() {
                let PVal::Int(number) = item else {
                    return None;
                };
                out.push(i64::try_from(*number).ok()?);
            }
            Some(out)
        }
        _ => None,
    }
}

fn last_segment(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn storage_dtype(storage_type: &str) -> Option<&'static str> {
    match last_segment(storage_type) {
        "FloatStorage" => Some("F32"),
        "DoubleStorage" => Some("F64"),
        "HalfStorage" => Some("F16"),
        "BFloat16Storage" => Some("BF16"),
        "LongStorage" => Some("I64"),
        "IntStorage" => Some("I32"),
        "ShortStorage" => Some("I16"),
        "CharStorage" => Some("I8"),
        "ByteStorage" => Some("U8"),
        "BoolStorage" => Some("BOOL"),
        "ComplexFloatStorage" => Some("C64"),
        "ComplexDoubleStorage" => Some("C128"),
        "QInt8Storage" => Some("QINT8"),
        "QUInt8Storage" => Some("QUINT8"),
        "QInt32Storage" => Some("QINT32"),
        "QUInt4x2Storage" => Some("QUINT4X2"),
        "QUInt2x4Storage" => Some("QUINT2X4"),
        _ => None,
    }
}

fn dtype_itemsize(dtype: &str) -> Option<u64> {
    match dtype {
        "BOOL" | "I8" | "U8" | "QINT8" | "QUINT8" => Some(1),
        "F16" | "BF16" | "I16" | "U16" => Some(2),
        "F32" | "I32" | "U32" | "QINT32" => Some(4),
        "F64" | "I64" | "U64" | "C64" => Some(8),
        "C128" => Some(16),
        _ => None,
    }
}

fn parse_storage_value(value: &PVal) -> Option<(String, StorageInfo)> {
    let mut current = value;
    for _ in 0..16 {
        match current {
            PVal::PersistentId(inner) => current = inner.as_ref(),
            _ => break,
        }
    }
    let items: Vec<PVal> = match current {
        PVal::Tuple(items) => {
            if items.len() > 32 {
                return None;
            }
            items.as_ref().clone()
        }
        PVal::List(items) => {
            let borrow = items.try_borrow().ok()?;
            if borrow.len() > 32 {
                return None;
            }
            borrow.clone()
        }
        _ => return None,
    };

    let mut storage_type: Option<String> = None;
    for item in &items {
        if let PVal::Global(global) = item {
            let base = last_segment(&global.name);
            if base.contains("Storage") {
                storage_type = Some(base.to_string());
                break;
            }
        }
    }

    let strings: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            PVal::Str(text) => Some(text.as_ref()),
            _ => None,
        })
        .collect();
    let mut key: Option<String> = None;
    let mut location: Option<String> = None;
    let mut key_int_index: Option<usize> = None;
    match items.first() {
        Some(PVal::Int(number)) => {
            key = Some(number.to_string());
            key_int_index = Some(0);
            location = strings.first().map(|text| (*text).to_string());
        }
        Some(PVal::Str(first)) if first.as_ref() == "storage" => {
            if let Some(value) = strings.get(1) {
                key = Some((*value).to_string());
            }
            if let Some(value) = strings.get(2) {
                location = Some((*value).to_string());
            }
        }
        _ => {
            if let Some(value) = strings.first() {
                key = Some((*value).to_string());
            }
            if let Some(value) = strings.get(1) {
                location = Some((*value).to_string());
            }
        }
    }
    let key = key?;
    let numel = items
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, item)| match item {
            PVal::Int(number) if Some(index) != key_int_index => u64::try_from(*number).ok(),
            _ => None,
        });
    let dtype = storage_type
        .as_deref()
        .and_then(storage_dtype)
        .map(str::to_string);
    Some((
        key,
        StorageInfo {
            storage_type,
            dtype,
            location,
            numel,
        },
    ))
}

fn dict_key_string(key: &PVal) -> Option<String> {
    match key {
        PVal::Str(text) => Some(text.to_string()),
        PVal::Int(number) => Some(number.to_string()),
        PVal::Bool(flag) => Some(if *flag { "true" } else { "false" }.to_string()),
        PVal::None => Some("null".to_string()),
        _ => None,
    }
}

fn dict_child_path(path: &str, key: &PVal, index: usize) -> String {
    match dict_key_string(key) {
        Some(key) => join_field(path, &key),
        None => {
            let base = if path.is_empty() { "$" } else { path };
            format!("{base}[key#{index}]")
        }
    }
}

fn join_field(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn join_index(path: &str, index: usize) -> String {
    if path.is_empty() {
        format!("[{index}]")
    } else {
        format!("{path}[{index}]")
    }
}

fn join_args(path: &str, index: usize) -> String {
    if path.is_empty() {
        format!("args[{index}]")
    } else {
        format!("{path}.args[{index}]")
    }
}

/* ------------------------------------------------------------------------- */
/* Tensor value statistics and bounded pairwise comparison                    */
/* ------------------------------------------------------------------------- */

#[derive(Clone)]
struct PreparedTensor {
    storage_key: String,
    dtype: String,
    scalar: ScalarType,
    shape: Vec<u64>,
    stride: Vec<i64>,
    storage_offset: u64,
    numel: u64,
}

enum TensorStatsOutcome {
    Stats(Value),
    Status(&'static str),
}

fn compute_pytorch_tensor_stats(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    prefix: &str,
    entries: &BTreeMap<String, EntrySummary>,
    entry_indices: &BTreeMap<String, usize>,
    extractor: &Extractor,
    endian: Option<Endian>,
) -> BTreeMap<String, TensorStatsOutcome> {
    let mut results = BTreeMap::new();
    let mut prepared: BTreeMap<String, PreparedTensor> = BTreeMap::new();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, info) in &extractor.tensors {
        match prepare_tensor(info) {
            Ok(tensor) => {
                groups
                    .entry(tensor.storage_key.clone())
                    .or_default()
                    .push(name.clone());
                prepared.insert(name.clone(), tensor);
            }
            Err(status) => {
                results.insert(name.clone(), TensorStatsOutcome::Status(status));
            }
        }
    }
    for (storage_key, names) in groups {
        let Some(storage) = extractor.storages.get(&storage_key) else {
            for name in names {
                results.insert(name, TensorStatsOutcome::Status("storage_missing"));
            }
            continue;
        };
        let Some(endian) = endian else {
            for name in names {
                results.insert(name, TensorStatsOutcome::Status("unsupported_byteorder"));
            }
            continue;
        };
        let storage_dtype = storage.dtype.as_deref();
        let storage_scalar = storage_dtype.and_then(pytorch_scalar_type);
        let expected_bytes = match (storage.numel, storage_scalar) {
            (Some(numel), Some(scalar)) => match numel.checked_mul(scalar.bytes() as u64) {
                Some(value) => Some(value),
                None => {
                    for name in &names {
                        results.insert(
                            name.clone(),
                            TensorStatsOutcome::Status("storage_size_overflow"),
                        );
                    }
                    continue;
                }
            },
            (None, Some(_)) => None,
            (_, None) => {
                for name in &names {
                    results.insert(
                        name.clone(),
                        TensorStatsOutcome::Status("unsupported_dtype"),
                    );
                }
                continue;
            }
        };
        let Some(expected_bytes) = expected_bytes else {
            for name in &names {
                results.insert(
                    name.clone(),
                    TensorStatsOutcome::Status("storage_size_unknown"),
                );
            }
            continue;
        };
        let zip_entry = storage_entry_name(prefix, &storage_key);
        let Some(entry_summary) = entries.get(&zip_entry) else {
            for name in &names {
                results.insert(name.clone(), TensorStatsOutcome::Status("storage_missing"));
            }
            continue;
        };
        if entry_summary.bytes != expected_bytes {
            for name in &names {
                results.insert(
                    name.clone(),
                    TensorStatsOutcome::Status("storage_size_mismatch"),
                );
            }
            continue;
        }
        let Some(entry_index) = entry_indices.get(&zip_entry).copied() else {
            for name in &names {
                results.insert(name.clone(), TensorStatsOutcome::Status("storage_missing"));
            }
            continue;
        };
        let storage_bytes =
            match read_entry_bounded(archive, entry_index, expected_bytes, "storage") {
                Ok(bytes) => bytes,
                Err(_) => {
                    for name in &names {
                        results.insert(
                            name.clone(),
                            TensorStatsOutcome::Status("storage_read_error"),
                        );
                    }
                    continue;
                }
            };
        for name in names {
            let Some(tensor) = prepared.get(&name) else {
                results.insert(name, TensorStatsOutcome::Status("missing_layout"));
                continue;
            };
            if storage_dtype != Some(tensor.dtype.as_str()) {
                results.insert(name, TensorStatsOutcome::Status("storage_dtype_mismatch"));
                continue;
            }
            let outcome = match summarize_prepared_tensor(&storage_bytes, tensor, endian) {
                Ok(stats) => TensorStatsOutcome::Stats(stats),
                Err(status) => TensorStatsOutcome::Status(status),
            };
            results.insert(name, outcome);
        }
    }
    results
}

fn prepare_tensor(info: &TensorInfo) -> Result<PreparedTensor, &'static str> {
    let dtype = info.dtype.as_deref().ok_or("missing_dtype")?;
    let scalar = pytorch_scalar_type(dtype).ok_or("unsupported_dtype")?;
    if dtype_itemsize(dtype) != Some(scalar.bytes() as u64) {
        return Err("unsupported_dtype");
    }
    let storage_key = info.storage_key.as_ref().ok_or("missing_layout")?;
    let shape = info.shape.as_ref().ok_or("missing_layout")?;
    let stride = info.stride.as_ref().ok_or("missing_layout")?;
    let storage_offset = info.storage_offset.ok_or("missing_layout")?;
    if stride.len() != shape.len() {
        return Err("stride_rank_mismatch");
    }
    let computed_numel = element_count(shape).ok_or("invalid_shape")?;
    if info.numel != Some(computed_numel) {
        return Err("invalid_shape");
    }
    Ok(PreparedTensor {
        storage_key: storage_key.clone(),
        dtype: dtype.to_string(),
        scalar,
        shape: shape.clone(),
        stride: stride.clone(),
        storage_offset,
        numel: computed_numel,
    })
}

fn summarize_prepared_tensor(
    bytes: &[u8],
    tensor: &PreparedTensor,
    endian: Endian,
) -> Result<Value, &'static str> {
    let width = tensor.scalar.bytes();
    if width == 0 || !bytes.len().is_multiple_of(width) {
        return Err("storage_size_mismatch");
    }
    let storage_elements = (bytes.len() / width) as u64;
    validate_tensor_layout(tensor, storage_elements)?;
    if tensor.numel == 0 {
        return summarize_indexed(0, |_| None).ok_or("invalid_layout");
    }
    let contiguous = is_contiguous_layout(&tensor.shape, &tensor.stride);
    if contiguous {
        summarize_indexed(tensor.numel, |index| {
            let element = tensor.storage_offset.checked_add(index)?;
            decode_tensor_element(bytes, element, tensor.scalar, endian, storage_elements)
        })
        .ok_or("storage_out_of_bounds")
    } else {
        let step = sampling_stride(tensor.numel);
        let sample_count = tensor.numel.div_ceil(step);
        let ops = sample_count
            .checked_mul(tensor.shape.len() as u64)
            .ok_or("gather_limit_exceeded")?;
        if ops > MAX_GATHER_INDEX_OPS {
            return Err("gather_limit_exceeded");
        }
        summarize_indexed(tensor.numel, |index| {
            let offset =
                tensor_element_offset(&tensor.shape, &tensor.stride, tensor.storage_offset, index)?;
            let element = u64::try_from(offset).ok()?;
            decode_tensor_element(bytes, element, tensor.scalar, endian, storage_elements)
        })
        .ok_or("storage_out_of_bounds")
    }
}

fn is_contiguous_layout(shape: &[u64], stride: &[i64]) -> bool {
    if shape.len() != stride.len() {
        return false;
    }
    let mut expected: i128 = 1;
    for index in (0..shape.len()).rev() {
        let dim = i128::from(shape[index]);
        if dim == 0 {
            return true;
        }
        if dim > 1 && i128::from(stride[index]) != expected {
            return false;
        }
        let Some(next) = expected.checked_mul(dim) else {
            return false;
        };
        expected = next;
    }
    true
}

fn validate_tensor_layout(
    tensor: &PreparedTensor,
    storage_elements: u64,
) -> Result<(), &'static str> {
    if tensor.shape.len() != tensor.stride.len() {
        return Err("stride_rank_mismatch");
    }
    if tensor.numel == 0 {
        return Ok(());
    }
    let mut min = i128::from(tensor.storage_offset);
    let mut max = min;
    for (dim, stride) in tensor.shape.iter().zip(tensor.stride.iter()) {
        if *dim == 0 {
            return Err("invalid_shape");
        }
        let steps = (i128::from(*dim) - 1)
            .checked_mul(i128::from(*stride))
            .ok_or("invalid_stride")?;
        if steps >= 0 {
            max = max.checked_add(steps).ok_or("invalid_stride")?;
        } else {
            min = min.checked_add(steps).ok_or("invalid_stride")?;
        }
    }
    if min < 0 || max >= i128::from(storage_elements) {
        return Err("storage_out_of_bounds");
    }
    Ok(())
}

fn tensor_element_offset(
    shape: &[u64],
    stride: &[i64],
    storage_offset: u64,
    mut index: u64,
) -> Option<i128> {
    if shape.len() != stride.len() {
        return None;
    }
    let mut offset = i128::from(storage_offset);
    for position in (0..shape.len()).rev() {
        let dim = *shape.get(position)?;
        if dim == 0 {
            return None;
        }
        let coordinate = index % dim;
        index /= dim;
        let step = i128::from(*stride.get(position)?);
        let delta = i128::from(coordinate).checked_mul(step)?;
        offset = offset.checked_add(delta)?;
    }
    if index != 0 {
        return None;
    }
    Some(offset)
}

fn decode_tensor_element(
    bytes: &[u8],
    element: u64,
    scalar: ScalarType,
    endian: Endian,
    storage_elements: u64,
) -> Option<f64> {
    if element >= storage_elements {
        return None;
    }
    let width = scalar.bytes();
    let offset = usize::try_from(element.checked_mul(width as u64)?).ok()?;
    let end = offset.checked_add(width)?;
    let slice = bytes.get(offset..end)?;
    Some(decode_scalar(slice, scalar, endian))
}

struct PytorchZipReader<'a> {
    archive: zip::ZipArchive<Cursor<&'a [u8]>>,
    indices: BTreeMap<String, usize>,
}

impl<'a> PytorchZipReader<'a> {
    fn open(bytes: &'a [u8]) -> Option<Self> {
        if !is_zip_signature(bytes) {
            return None;
        }
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
        let len = archive.len();
        if len > MAX_ZIP_ENTRIES {
            return None;
        }
        let mut indices = BTreeMap::new();
        for index in 0..len {
            let raw = archive.by_index_raw(index).ok()?;
            if raw.is_dir() {
                continue;
            }
            indices.insert(raw.name().to_string(), index);
        }
        Some(Self { archive, indices })
    }

    fn read_entry(
        &mut self,
        name: &str,
        expected_bytes: Option<u64>,
        max_bytes: u64,
    ) -> Option<Vec<u8>> {
        let index = *self.indices.get(name)?;
        let raw_size = {
            let raw = self.archive.by_index_raw(index).ok()?;
            if raw.is_dir() || raw.encrypted() {
                return None;
            }
            raw.size()
        };
        if raw_size > max_bytes || raw_size > MAX_ENTRY_BYTES {
            return None;
        }
        if let Some(expected) = expected_bytes
            && raw_size != expected
        {
            return None;
        }
        let bytes = read_entry_bounded(&mut self.archive, index, raw_size, "storage").ok()?;
        if bytes.len() as u64 != raw_size {
            return None;
        }
        Some(bytes)
    }
}

struct StorageRef {
    zip_entry: String,
    expected_bytes: Option<u64>,
}

fn parse_tensor_layout_json(tensor: &Value) -> Option<PreparedTensor> {
    let dtype = tensor.get("dtype")?.as_str()?;
    let scalar = pytorch_scalar_type(dtype)?;
    if dtype_itemsize(dtype) != Some(scalar.bytes() as u64) {
        return None;
    }
    let shape_values = tensor.get("shape")?.as_array()?;
    if shape_values.len() > MAX_TENSOR_DIMS {
        return None;
    }
    let mut shape = Vec::with_capacity(shape_values.len());
    for value in shape_values {
        shape.push(value.as_u64()?);
    }
    let stride_values = tensor.get("stride")?.as_array()?;
    if stride_values.len() != shape.len() {
        return None;
    }
    let mut stride = Vec::with_capacity(stride_values.len());
    for value in stride_values {
        stride.push(value.as_i64()?);
    }
    let storage_offset = tensor.get("storage_offset")?.as_u64()?;
    let storage_key = tensor.get("storage_key")?.as_str()?.to_string();
    let numel = element_count(&shape)?;
    if let Some(declared) = tensor.get("numel")
        && declared.as_u64()? != numel
    {
        return None;
    }
    Some(PreparedTensor {
        storage_key,
        dtype: dtype.to_string(),
        scalar,
        shape,
        stride,
        storage_offset,
        numel,
    })
}

fn parse_storage_ref_json(
    storages: &Map<String, Value>,
    prefix: &str,
    tensor: &PreparedTensor,
) -> Option<StorageRef> {
    let storage = storages.get(&tensor.storage_key)?.as_object()?;
    if !storage.get("present").and_then(Value::as_bool)? {
        return None;
    }
    if let Some(dtype) = storage.get("dtype").and_then(Value::as_str)
        && dtype != tensor.dtype
    {
        return None;
    }
    let width = tensor.scalar.bytes() as u64;
    let computed_expected = match storage.get("numel").and_then(Value::as_u64) {
        Some(numel) => Some(numel.checked_mul(width)?),
        None => None,
    };
    let declared = storage.get("expected_bytes").and_then(Value::as_u64);
    if let (Some(declared), Some(computed)) = (declared, computed_expected)
        && declared != computed
    {
        return None;
    }
    let expected_bytes = declared.or(computed_expected);
    let zip_entry = match storage.get("zip_entry").and_then(Value::as_str) {
        Some(name) => name.to_string(),
        None => storage_entry_name(prefix, &tensor.storage_key),
    };
    Some(StorageRef {
        zip_entry,
        expected_bytes,
    })
}

fn read_storage_bounded(
    reader: &mut PytorchZipReader<'_>,
    storage: &StorageRef,
    budget: &mut u64,
) -> Option<Vec<u8>> {
    let max_bytes = (*budget).min(MAX_ENTRY_BYTES);
    let bytes = reader.read_entry(&storage.zip_entry, storage.expected_bytes, max_bytes)?;
    let len = u64::try_from(bytes.len()).ok()?;
    *budget = budget.checked_sub(len)?;
    Some(bytes)
}

fn json_byteorder(value: &Value) -> Option<Endian> {
    match value.get("byteorder").and_then(Value::as_str) {
        None | Some("little") => Some(Endian::Little),
        Some("big") => Some(Endian::Big),
        Some(_) => None,
    }
}

fn resolve_tensor_element(tensor: &PreparedTensor, contiguous: bool, index: u64) -> Option<u64> {
    if contiguous {
        tensor.storage_offset.checked_add(index)
    } else {
        let offset =
            tensor_element_offset(&tensor.shape, &tensor.stride, tensor.storage_offset, index)?;
        u64::try_from(offset).ok()
    }
}

fn compare_prepared_tensors(
    left_bytes: &[u8],
    left: &PreparedTensor,
    left_endian: Endian,
    right_bytes: &[u8],
    right: &PreparedTensor,
    right_endian: Endian,
) -> Option<RawComparison> {
    let width = left.scalar.bytes();
    if left.scalar != right.scalar || width == 0 {
        return None;
    }
    if !left_bytes.len().is_multiple_of(width) || !right_bytes.len().is_multiple_of(width) {
        return None;
    }
    if left.numel != right.numel {
        return None;
    }
    let left_storage_elements = (left_bytes.len() / width) as u64;
    let right_storage_elements = (right_bytes.len() / width) as u64;
    validate_tensor_layout(left, left_storage_elements).ok()?;
    validate_tensor_layout(right, right_storage_elements).ok()?;
    let left_contiguous = is_contiguous_layout(&left.shape, &left.stride);
    let right_contiguous = is_contiguous_layout(&right.shape, &right.stride);
    let step = sampling_stride(left.numel);
    let sample_count = if left.numel == 0 {
        0
    } else {
        left.numel.div_ceil(step)
    };
    let mut index_ops: u64 = 0;
    if !left_contiguous {
        let ops = sample_count.checked_mul(left.shape.len() as u64)?;
        index_ops = index_ops.checked_add(ops)?;
    }
    if !right_contiguous {
        let ops = sample_count.checked_mul(right.shape.len() as u64)?;
        index_ops = index_ops.checked_add(ops)?;
    }
    if index_ops > MAX_GATHER_INDEX_OPS {
        return None;
    }
    compare_indexed(left.numel, |index| {
        let left_element = resolve_tensor_element(left, left_contiguous, index)?;
        let right_element = resolve_tensor_element(right, right_contiguous, index)?;
        Some((
            decode_tensor_element(
                left_bytes,
                left_element,
                left.scalar,
                left_endian,
                left_storage_elements,
            )?,
            decode_tensor_element(
                right_bytes,
                right_element,
                right.scalar,
                right_endian,
                right_storage_elements,
            )?,
        ))
    })
}

fn to_numeric_comparison(path: &str, dtype: &str, raw: RawComparison) -> NumericComparison {
    NumericComparison {
        path: path.to_string(),
        dtype: dtype.to_string(),
        elements: raw.elements,
        compared_elements: raw.compared_elements,
        sampled: raw.sampled,
        changed_values: raw.changed_values,
        max_abs_delta: raw.max_abs_delta,
        mean_abs_delta: raw.mean_abs_delta,
        relative_l2: raw.relative_l2,
        cosine_similarity: raw.cosine_similarity,
    }
}

/// Pair tensors from two parsed PyTorch checkpoints by name and compute
/// bounded numeric delta metrics from their storage ZIP payloads.
pub(crate) fn compare_pytorch(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
    out: &mut Vec<NumericComparison>,
) {
    let (Some(left_endian), Some(right_endian)) =
        (json_byteorder(left_value), json_byteorder(right_value))
    else {
        return;
    };
    let (Some(left_pickle), Some(right_pickle)) =
        (left_value.get("pickle"), right_value.get("pickle"))
    else {
        return;
    };
    let (Some(left_tensors), Some(right_tensors)) = (
        left_pickle.get("tensors").and_then(Value::as_object),
        right_pickle.get("tensors").and_then(Value::as_object),
    ) else {
        return;
    };
    let (Some(left_storages), Some(right_storages)) = (
        left_pickle.get("storages").and_then(Value::as_object),
        right_pickle.get("storages").and_then(Value::as_object),
    ) else {
        return;
    };
    let left_prefix = left_value
        .get("archive")
        .and_then(|archive| archive.get("prefix"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let right_prefix = right_value
        .get("archive")
        .and_then(|archive| archive.get("prefix"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (Some(mut left_zip), Some(mut right_zip)) = (
        PytorchZipReader::open(left_bytes),
        PytorchZipReader::open(right_bytes),
    ) else {
        return;
    };
    let mut left_budget = MAX_TOTAL_BYTES;
    let mut right_budget = MAX_TOTAL_BYTES;
    for (name, left_tensor_value) in left_tensors {
        let Some(right_tensor_value) = right_tensors.get(name) else {
            continue;
        };
        let Some(left_tensor) = parse_tensor_layout_json(left_tensor_value) else {
            continue;
        };
        let Some(right_tensor) = parse_tensor_layout_json(right_tensor_value) else {
            continue;
        };
        if left_tensor.dtype != right_tensor.dtype
            || left_tensor.shape != right_tensor.shape
            || left_tensor.numel != right_tensor.numel
        {
            continue;
        }
        let Some(left_storage) = parse_storage_ref_json(left_storages, left_prefix, &left_tensor)
        else {
            continue;
        };
        let Some(right_storage) =
            parse_storage_ref_json(right_storages, right_prefix, &right_tensor)
        else {
            continue;
        };
        let Some(left_data) = read_storage_bounded(&mut left_zip, &left_storage, &mut left_budget)
        else {
            continue;
        };
        let Some(right_data) =
            read_storage_bounded(&mut right_zip, &right_storage, &mut right_budget)
        else {
            continue;
        };
        let Some(comparison) = compare_prepared_tensors(
            &left_data,
            &left_tensor,
            left_endian,
            &right_data,
            &right_tensor,
            right_endian,
        ) else {
            continue;
        };
        out.push(to_numeric_comparison(
            &format!("$.pickle.tensors.{name}"),
            &left_tensor.dtype,
            comparison,
        ));
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/pytorch.rs"]
mod tests;
