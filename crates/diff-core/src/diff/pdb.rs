//! Bounded, panic-safe parser for Microsoft Program Database (`.pdb`) MSF
//! containers.
//!
//! Supported scope:
//!
//! - MSF 7.00 ("Big MSF") superblock, free page map summary, stacked block map
//!   pages, bounded stream directory, and checked stream block reads/digests.
//! - PDB info stream (stream 1): version, signature timestamp, age, GUID,
//!   named stream map (string buffer + PDB hash table) and feature signatures.
//! - DBI stream (stream 3): header fields, substream sizes, optional debug
//!   header, bounded module info (names/object file names), file info source
//!   list, and section contribution summary.
//! - TPI (stream 2) and, when the info stream advertises an ID stream, IPI
//!   (stream 4): header fields, type index range, record count/kind histogram,
//!   SHA-256 over the raw record bytes, and bounded CodeView type/ID record
//!   summaries with per-record digests for common `LF_*` kinds. Summaries are
//!   capped (records, fieldlist members, arglists, method lists, array
//!   dimensions, build-info entries) and malformed records are reported without
//!   aborting the whole container.
//! - `/names` string table: header, string buffer, hash table bounds and
//!   epilogue summary.
//! - MSF 2.00 ("Small MSF") header and stream directory are validated and
//!   summarized with per-stream digests and bounded prefix/suffix payload
//!   summaries; legacy PDB 2.0 stream payloads are not semantically decoded.
//!
//! Every offset, block index, length and substream size is checked before use.
//! Malformed or truncated containers return `Err`, allowing the engine to fall
//! back to a binary diff. Output JSON is deterministic (sorted maps/lists where
//! the source order is hash-table derived) and large summaries carry explicit
//! truncation markers.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MSF7_MAGIC: &[u8] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0";
const MSF2_MAGIC: &[u8] = b"Microsoft C/C++ program database 2.00\r\n\x1aJG\0\0";

const NIL_STREAM_SIZE: u32 = u32::MAX;
const INVALID_STREAM_INDEX: u16 = u16::MAX;

const MAX_STREAMS: usize = 1_000_000;
const MAX_STREAMS_OUTPUT: usize = 4096;
const MAX_DIRECTORY_BLOCKS_OUTPUT: usize = 64;
const MAX_NAMED_STREAMS_OUTPUT: usize = 4096;
const MAX_MODULES_PARSE: usize = 100_000;
const MAX_MODULES_OUTPUT: usize = 2048;
const MAX_SOURCE_FILES_OUTPUT: usize = 1024;
const MAX_SECTIONS_OUTPUT: usize = 4096;
const MAX_NAMES_STRINGS: usize = 256;
const MAX_DEBUG_HEADER_ENTRIES: usize = 64;
const MAX_TPI_RECORD_SUMMARIES: usize = 512;
const MAX_TPI_ARGLIST_ENTRIES: usize = 256;
const MAX_TPI_FIELDLIST_MEMBERS: usize = 128;
const MAX_TPI_METHODLIST_ENTRIES: usize = 128;
const MAX_TPI_ARRAY_DIMENSIONS: usize = 32;
const MAX_TPI_BUILDINFO_ENTRIES: usize = 64;
const MSF2_STREAM_PREFIX_BYTES: usize = 32;
const MSF2_STREAM_SUFFIX_BYTES: usize = 16;

const MIN_STREAM_DIGEST_BUDGET: u64 = 16 * 1024 * 1024;
const MAX_STREAM_DIGEST_BUDGET: u64 = 1024 * 1024 * 1024;

const PDB_INFO_VC70: u32 = 20000404;
const PDB_INFO_VC80: u32 = 20030901;
const PDB_INFO_VC110: u32 = 20091201;
const PDB_INFO_VC140: u32 = 20140508;

const PDB_TPI_V40: u32 = 19950410;
const PDB_TPI_V41: u32 = 19951122;
const PDB_TPI_V50: u32 = 19961031;
const PDB_TPI_V70: u32 = 19990903;
const PDB_TPI_V80: u32 = 20040203;

const PDB_DBI_V70: u32 = 19990903;

const DBI_SEC_CONTRIB_VER60: u32 = 0xEFFE_0000 + 19970605;
const DBI_SEC_CONTRIB_V2: u32 = 0xEFFE_0000 + 20140516;
const NAMES_STRING_TABLE_SIGNATURE: u32 = 0xEFFE_EFFE;

const FEATURE_CV110: u32 = 20091201;
const FEATURE_CV140: u32 = 20140508;
const FEATURE_NO_TYPE_MERGE: u32 = 0x4D54_4F4E;
const FEATURE_MINIMAL_DEBUG_INFO: u32 = 0x494E_494D;

const DEBUG_HEADER_TYPES: [&str; 11] = [
    "fpo",
    "exception",
    "fixup",
    "omap_to_src",
    "omap_from_src",
    "section_hdr",
    "token_rid_map",
    "xdata",
    "pdata",
    "new_fpo",
    "section_hdr_orig",
];

/// Detection helper for MSF 7.00 and MSF 2.00 PDB containers.
pub(crate) fn looks_like_pdb(bytes: &[u8]) -> bool {
    bytes.starts_with(MSF7_MAGIC) || bytes.starts_with(MSF2_MAGIC)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

fn format_guid(raw: &[u8]) -> Result<String, String> {
    let bytes: [u8; 16] = raw
        .try_into()
        .map_err(|_| "PDB: GUID has invalid length".to_string())?;
    let data1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let data2 = u16::from_le_bytes([bytes[4], bytes[5]]);
    let data3 = u16::from_le_bytes([bytes[6], bytes[7]]);
    Ok(format!(
        "{data1:08x}-{data2:04x}-{data3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

fn is_valid_block_size(size: u32) -> bool {
    matches!(size, 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768)
}

fn is_valid_small_block_size(size: u32) -> bool {
    matches!(size, 512 | 1024 | 2048 | 4096)
}

fn ceil_div_u64(value: u64, divisor: u64) -> Option<u64> {
    if divisor == 0 {
        return None;
    }
    value.checked_add(divisor - 1).map(|v| v / divisor)
}

fn align_to_4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|v| v & !3)
}

fn fixed_array<const N: usize>(slice: &[u8]) -> Option<[u8; N]> {
    slice.try_into().ok()
}

fn le_u16(slice: &[u8]) -> Result<u16, String> {
    fixed_array::<2>(slice)
        .map(u16::from_le_bytes)
        .ok_or_else(|| "PDB: truncated u16".to_string())
}

fn le_u32(slice: &[u8]) -> Result<u32, String> {
    fixed_array::<4>(slice)
        .map(u32::from_le_bytes)
        .ok_or_else(|| "PDB: truncated u32".to_string())
}

fn slice_u16_at(slice: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| "PDB: offset overflow".to_string())?;
    let bytes = slice
        .get(offset..end)
        .ok_or_else(|| "PDB: truncated u16".to_string())?;
    le_u16(bytes)
}

fn slice_u32_at(slice: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "PDB: offset overflow".to_string())?;
    let bytes = slice
        .get(offset..end)
        .ok_or_else(|| "PDB: truncated u32".to_string())?;
    le_u32(bytes)
}

fn slice_i32_at(slice: &[u8], offset: usize) -> Result<i32, String> {
    Ok(slice_u32_at(slice, offset)? as i32)
}

fn cstring_at(bytes: &[u8], offset: usize) -> Result<&[u8], String> {
    let rest = bytes
        .get(offset..)
        .ok_or_else(|| "PDB: string offset out of range".to_string())?;
    let end = rest
        .iter()
        .position(|&byte| byte == 0)
        .ok_or_else(|| "PDB: unterminated string".to_string())?;
    Ok(&rest[..end])
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn position(&self) -> usize {
        self.pos
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn read_bytes(&mut self, len: usize, what: &str) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| format!("PDB: {what}: offset overflow"))?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            format!(
                "PDB: {what}: truncated (need {len} bytes, have {})",
                self.remaining()
            )
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize, what: &str) -> Result<(), String> {
        self.read_bytes(len, what).map(|_| ())
    }

    fn read_u16(&mut self, what: &str) -> Result<u16, String> {
        let bytes = self.read_bytes(2, what)?;
        le_u16(bytes).map_err(|error| format!("PDB: {what}: {error}"))
    }

    fn read_u32(&mut self, what: &str) -> Result<u32, String> {
        let bytes = self.read_bytes(4, what)?;
        le_u32(bytes).map_err(|error| format!("PDB: {what}: {error}"))
    }

    fn read_i32(&mut self, what: &str) -> Result<i32, String> {
        Ok(self.read_u32(what)? as i32)
    }

    fn read_u8(&mut self, what: &str) -> Result<u8, String> {
        let bytes = self.read_bytes(1, what)?;
        bytes
            .first()
            .copied()
            .ok_or_else(|| format!("PDB: {what}: truncated u8"))
    }

    fn read_i8(&mut self, what: &str) -> Result<i8, String> {
        Ok(self.read_u8(what)? as i8)
    }

    fn read_i16(&mut self, what: &str) -> Result<i16, String> {
        Ok(self.read_u16(what)? as i16)
    }

    fn read_u64(&mut self, what: &str) -> Result<u64, String> {
        let bytes = self.read_bytes(8, what)?;
        fixed_array::<8>(bytes)
            .map(u64::from_le_bytes)
            .ok_or_else(|| format!("PDB: {what}: truncated u64"))
    }

    fn read_i64(&mut self, what: &str) -> Result<i64, String> {
        Ok(self.read_u64(what)? as i64)
    }

    fn remaining_slice(&self) -> &'a [u8] {
        match self.data.get(self.pos..) {
            Some(slice) => slice,
            None => &[],
        }
    }

    fn read_cstr(&mut self, what: &str) -> Result<&'a [u8], String> {
        let rest = self
            .data
            .get(self.pos..)
            .ok_or_else(|| format!("PDB: {what}: offset out of range"))?;
        let end = rest
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| format!("PDB: {what}: unterminated string"))?;
        self.pos = self
            .pos
            .checked_add(end + 1)
            .ok_or_else(|| format!("PDB: {what}: offset overflow"))?;
        Ok(&rest[..end])
    }
}

fn block_slice(
    bytes: &[u8],
    block_size: u32,
    index: u32,
    num_blocks: u32,
) -> Result<&[u8], String> {
    if index >= num_blocks {
        return Err(format!(
            "PDB: block index {index} out of range ({num_blocks} blocks)"
        ));
    }
    let block_size = block_size as usize;
    let start = (index as usize)
        .checked_mul(block_size)
        .ok_or_else(|| "PDB: block offset overflow".to_string())?;
    let end = start
        .checked_add(block_size)
        .ok_or_else(|| "PDB: block offset overflow".to_string())?;
    bytes
        .get(start..end)
        .ok_or_else(|| format!("PDB: truncated block {index}"))
}

fn count_set_bits_prefix(bitmap: &[u8], bits: u64) -> u64 {
    let full_bytes = (bits / 8).min(bitmap.len() as u64) as usize;
    let mut total = 0u64;
    for &byte in bitmap.iter().take(full_bytes) {
        total += u64::from(byte.count_ones());
    }
    let remaining_bits = bits % 8;
    if remaining_bits > 0
        && let Some(&byte) = bitmap.get(full_bytes)
    {
        let mask = (1u8 << remaining_bits) - 1;
        total += u64::from((byte & mask).count_ones());
    }
    total
}

fn stream_digest_budget(file_size: usize) -> u64 {
    (file_size as u64)
        .saturating_mul(4)
        .clamp(MIN_STREAM_DIGEST_BUDGET, MAX_STREAM_DIGEST_BUDGET)
}

struct Msf7Stream {
    size: Option<u32>,
    blocks: Vec<u32>,
}

struct Msf7Container {
    block_size: u32,
    active_fpm: u32,
    num_blocks: u32,
    directory_bytes: u32,
    unknown: u32,
    block_map_addr: u32,
    block_map_page_count: usize,
    available_blocks: u32,
    directory_blocks: Vec<u32>,
    directory_sha256: String,
    streams: Vec<Msf7Stream>,
    fpm_intervals: u32,
    fpm_free_blocks: u64,
    fpm_used_blocks: u64,
    fpm_sha256: String,
}

impl Msf7Container {
    fn block_slice<'a>(&self, bytes: &'a [u8], index: u32) -> Result<&'a [u8], String> {
        block_slice(bytes, self.block_size, index, self.num_blocks)
    }

    fn stream_data(&self, bytes: &[u8], index: usize) -> Result<Vec<u8>, String> {
        let stream = self
            .streams
            .get(index)
            .ok_or_else(|| format!("PDB: stream {index} does not exist"))?;
        let Some(size) = stream.size else {
            return Ok(Vec::new());
        };
        let size = usize::try_from(size)
            .map_err(|_| format!("PDB: stream {index} size does not fit in memory"))?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(size)
            .map_err(|_| format!("PDB: unable to allocate stream {index}"))?;
        let mut remaining = size;
        for &block in &stream.blocks {
            if remaining == 0 {
                break;
            }
            let slice = self.block_slice(bytes, block)?;
            let take = remaining.min(slice.len());
            output.extend_from_slice(&slice[..take]);
            remaining -= take;
        }
        if remaining != 0 {
            return Err(format!("PDB: stream {index} is truncated"));
        }
        Ok(output)
    }

    fn stream_present(&self, index: usize) -> bool {
        self.streams
            .get(index)
            .and_then(|stream| stream.size)
            .is_some_and(|size| size > 0)
    }
}

fn parse_msf7_container(bytes: &[u8]) -> Result<Msf7Container, String> {
    if bytes.len() < 56 {
        return Err(format!(
            "PDB: truncated MSF 7.00 superblock (need 56 bytes, have {})",
            bytes.len()
        ));
    }
    if !bytes.starts_with(MSF7_MAGIC) {
        return Err("PDB: invalid MSF 7.00 magic signature".to_string());
    }
    let mut reader = Reader::new(bytes);
    reader.skip(MSF7_MAGIC.len(), "MSF superblock magic")?;
    let block_size = reader.read_u32("MSF block size")?;
    let active_fpm = reader.read_u32("MSF free block map block")?;
    let num_blocks = reader.read_u32("MSF block count")?;
    let directory_bytes = reader.read_u32("MSF directory bytes")?;
    let unknown = reader.read_u32("MSF unknown field")?;
    let block_map_addr = reader.read_u32("MSF block map address")?;

    if !is_valid_block_size(block_size) {
        return Err(format!("PDB: unsupported MSF block size {block_size}"));
    }
    if active_fpm != 1 && active_fpm != 2 {
        return Err(format!(
            "PDB: free block map block {active_fpm} is invalid (must be 1 or 2)"
        ));
    }
    if num_blocks < 4 {
        return Err(format!(
            "PDB: invalid MSF block count {num_blocks} (minimum is 4)"
        ));
    }
    if directory_bytes == 0 || !directory_bytes.is_multiple_of(4) {
        return Err(format!(
            "PDB: invalid MSF directory size {directory_bytes} (must be a nonzero multiple of 4)"
        ));
    }
    let block_size_usize = block_size as usize;
    if !bytes.len().is_multiple_of(block_size_usize) {
        return Err(format!(
            "PDB: file size {} is not a multiple of block size {block_size}",
            bytes.len()
        ));
    }
    let available_blocks_u64 = (bytes.len() / block_size_usize) as u64;
    if u64::from(num_blocks) > available_blocks_u64 {
        return Err(format!(
            "PDB: truncated MSF container (declared {num_blocks} blocks, file has {available_blocks_u64})"
        ));
    }
    if block_map_addr == 0 || block_map_addr >= num_blocks {
        return Err(format!(
            "PDB: block map address {block_map_addr} is invalid for {num_blocks} blocks"
        ));
    }

    let num_dir_blocks_u64 = ceil_div_u64(u64::from(directory_bytes), u64::from(block_size))
        .ok_or_else(|| "PDB: MSF directory block count overflow".to_string())?;
    if num_dir_blocks_u64 == 0 || num_dir_blocks_u64 > u64::from(num_blocks) {
        return Err(format!(
            "PDB: directory requires {num_dir_blocks_u64} blocks, exceeding MSF block count {num_blocks}"
        ));
    }
    let num_dir_blocks = usize::try_from(num_dir_blocks_u64)
        .map_err(|_| "PDB: directory block count too large".to_string())?;
    let dir_map_bytes_u64 = num_dir_blocks_u64
        .checked_mul(4)
        .ok_or_else(|| "PDB: directory block map size overflow".to_string())?;
    let num_map_pages_u64 =
        ceil_div_u64(dir_map_bytes_u64, u64::from(block_size)).unwrap_or(u64::MAX);
    let num_map_pages = usize::try_from(num_map_pages_u64)
        .map_err(|_| "PDB: block map page count too large".to_string())?;
    if num_map_pages == 0 {
        return Err("PDB: block map has no pages".to_string());
    }
    if num_map_pages_u64 > u64::from(num_blocks) {
        return Err("PDB: block map page count exceeds MSF block count".to_string());
    }

    // The superblock's BlockMapAddr is the first entry of the stacked block map
    // page list. Extra map pages (only for huge directories) follow it in the
    // header page.
    let mut map_pages = Vec::new();
    map_pages
        .try_reserve_exact(num_map_pages)
        .map_err(|_| "PDB: unable to allocate block map page list".to_string())?;
    map_pages.push(block_map_addr);
    for _ in 1..num_map_pages {
        let page = reader.read_u32("MSF block map page list")?;
        map_pages.push(page);
    }
    if reader.position() > block_size_usize {
        return Err("PDB: block map page list exceeds the superblock page".to_string());
    }
    for &page in &map_pages {
        if page == 0 || page >= num_blocks {
            return Err(format!(
                "PDB: block map page {page} is out of range ({num_blocks} blocks)"
            ));
        }
    }

    let dir_map_bytes = usize::try_from(dir_map_bytes_u64)
        .map_err(|_| "PDB: directory block map too large".to_string())?;
    let mut map_bytes = Vec::new();
    map_bytes
        .try_reserve_exact(dir_map_bytes)
        .map_err(|_| "PDB: unable to allocate directory block map".to_string())?;
    for &page in &map_pages {
        if map_bytes.len() >= dir_map_bytes {
            break;
        }
        let slice = block_slice(bytes, block_size, page, num_blocks)?;
        let take = (dir_map_bytes - map_bytes.len()).min(slice.len());
        map_bytes.extend_from_slice(&slice[..take]);
    }
    if map_bytes.len() != dir_map_bytes {
        return Err("PDB: truncated block map pages".to_string());
    }
    let mut map_reader = Reader::new(&map_bytes);
    let mut directory_blocks = Vec::new();
    directory_blocks
        .try_reserve_exact(num_dir_blocks)
        .map_err(|_| "PDB: unable to allocate directory block list".to_string())?;
    for _ in 0..num_dir_blocks {
        let block = map_reader.read_u32("directory block index")?;
        if block >= num_blocks {
            return Err(format!(
                "PDB: directory block index {block} out of range ({num_blocks} blocks)"
            ));
        }
        directory_blocks.push(block);
    }

    let directory_len = directory_bytes as usize;
    let mut directory = Vec::new();
    directory
        .try_reserve_exact(directory_len)
        .map_err(|_| "PDB: unable to allocate stream directory".to_string())?;
    let mut directory_remaining = directory_len;
    for &block in &directory_blocks {
        if directory_remaining == 0 {
            break;
        }
        let slice = block_slice(bytes, block_size, block, num_blocks)?;
        let take = directory_remaining.min(slice.len());
        directory.extend_from_slice(&slice[..take]);
        directory_remaining -= take;
    }
    if directory_remaining != 0 {
        return Err("PDB: truncated stream directory blocks".to_string());
    }
    let directory_sha256 = sha256_hex(&directory);

    let mut directory_reader = Reader::new(&directory);
    let stream_count = directory_reader.read_u32("stream directory stream count")?;
    if stream_count == 0 {
        return Err("PDB: stream directory contains no streams".to_string());
    }
    let stream_count_usize = usize::try_from(stream_count)
        .map_err(|_| "PDB: stream count does not fit in memory".to_string())?;
    if stream_count_usize > MAX_STREAMS {
        return Err(format!(
            "PDB: stream count {stream_count_usize} exceeds the {MAX_STREAMS} stream limit"
        ));
    }
    let mut sizes = Vec::new();
    sizes
        .try_reserve_exact(stream_count_usize)
        .map_err(|_| "PDB: unable to allocate stream size list".to_string())?;
    for _ in 0..stream_count_usize {
        sizes.push(directory_reader.read_u32("stream size")?);
    }
    let mut block_counts = Vec::new();
    block_counts
        .try_reserve_exact(stream_count_usize)
        .map_err(|_| "PDB: unable to allocate stream block counts".to_string())?;
    let mut total_stream_blocks = 0u64;
    for &size in &sizes {
        let count = if size == NIL_STREAM_SIZE {
            0
        } else {
            ceil_div_u64(u64::from(size), u64::from(block_size))
                .ok_or_else(|| "PDB: stream block count overflow".to_string())?
        };
        if count > u64::from(num_blocks) {
            return Err(format!(
                "PDB: stream of {size} bytes needs {count} blocks, exceeding MSF block count {num_blocks}"
            ));
        }
        total_stream_blocks = total_stream_blocks
            .checked_add(count)
            .ok_or_else(|| "PDB: total stream block count overflow".to_string())?;
        block_counts.push(count);
    }
    let expected_directory_entries = 1u64
        .checked_add(stream_count as u64)
        .and_then(|value| value.checked_add(total_stream_blocks))
        .ok_or_else(|| "PDB: stream directory entry count overflow".to_string())?;
    let expected_directory_bytes = expected_directory_entries
        .checked_mul(4)
        .ok_or_else(|| "PDB: stream directory byte count overflow".to_string())?;
    if expected_directory_bytes != u64::from(directory_bytes) {
        return Err(format!(
            "PDB: stream directory size mismatch (declared {directory_bytes} bytes, streams require {expected_directory_bytes})"
        ));
    }

    let mut streams = Vec::new();
    streams
        .try_reserve_exact(stream_count_usize)
        .map_err(|_| "PDB: unable to allocate stream table".to_string())?;
    for (index, &size) in sizes.iter().enumerate() {
        let count = block_counts[index] as usize;
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(count)
            .map_err(|_| format!("PDB: unable to allocate blocks for stream {index}"))?;
        for _ in 0..count {
            let block = directory_reader.read_u32("stream block index")?;
            if block >= num_blocks {
                return Err(format!(
                    "PDB: stream {index} references block {block} out of range ({num_blocks} blocks)"
                ));
            }
            blocks.push(block);
        }
        let stream_size = if size == NIL_STREAM_SIZE {
            None
        } else {
            Some(size)
        };
        streams.push(Msf7Stream {
            size: stream_size,
            blocks,
        });
    }
    if !directory_reader.is_empty() {
        return Err(format!(
            "PDB: stream directory has {} trailing bytes",
            directory_reader.remaining()
        ));
    }

    let interval_bits = u64::from(block_size)
        .checked_mul(8)
        .ok_or_else(|| "PDB: FPM interval overflow".to_string())?;
    let intervals_u64 = ceil_div_u64(u64::from(num_blocks), interval_bits)
        .ok_or_else(|| "PDB: FPM interval count overflow".to_string())?;
    let fpm_intervals = u32::try_from(intervals_u64)
        .map_err(|_| "PDB: FPM interval count too large".to_string())?;
    let fpm_bitmap_len = usize::try_from(ceil_div_u64(u64::from(num_blocks), 8).unwrap_or(0))
        .map_err(|_| "PDB: FPM size too large".to_string())?;
    let mut fpm_bitmap = Vec::new();
    fpm_bitmap
        .try_reserve_exact(fpm_bitmap_len)
        .map_err(|_| "PDB: unable to allocate FPM bitmap".to_string())?;
    for interval in 0..intervals_u64 {
        let block_index_u64 = u64::from(active_fpm)
            .checked_add(
                interval
                    .checked_mul(u64::from(block_size))
                    .ok_or_else(|| "PDB: FPM block index overflow".to_string())?,
            )
            .ok_or_else(|| "PDB: FPM block index overflow".to_string())?;
        let block_index = u32::try_from(block_index_u64)
            .map_err(|_| "PDB: FPM block index too large".to_string())?;
        let slice = block_slice(bytes, block_size, block_index, num_blocks)?;
        if fpm_bitmap.len() < fpm_bitmap_len {
            let take = (fpm_bitmap_len - fpm_bitmap.len()).min(slice.len());
            fpm_bitmap.extend_from_slice(&slice[..take]);
        }
    }
    if fpm_bitmap.len() != fpm_bitmap_len {
        return Err("PDB: truncated free page map".to_string());
    }
    let fpm_free_blocks = count_set_bits_prefix(&fpm_bitmap, u64::from(num_blocks));
    let fpm_used_blocks = u64::from(num_blocks).saturating_sub(fpm_free_blocks);
    let fpm_sha256 = sha256_hex(&fpm_bitmap);

    Ok(Msf7Container {
        block_size,
        active_fpm,
        num_blocks,
        directory_bytes,
        unknown,
        block_map_addr,
        block_map_page_count: num_map_pages,
        available_blocks: available_blocks_u64 as u32,
        directory_blocks,
        directory_sha256,
        streams,
        fpm_intervals,
        fpm_free_blocks,
        fpm_used_blocks,
        fpm_sha256,
    })
}

fn max_hash_load(capacity: u32) -> u64 {
    u64::from(capacity) * 2 / 3 + 1
}

fn read_sparse_bitvector(
    reader: &mut Reader<'_>,
    capacity: u32,
    what: &str,
) -> Result<Vec<u32>, String> {
    let num_words = reader.read_u32(what)?;
    let max_words = u64::from(capacity).div_ceil(32);
    if u64::from(num_words) > max_words {
        return Err(format!(
            "PDB: {what} has {num_words} words, exceeding capacity {capacity}"
        ));
    }
    let num_words_usize = num_words as usize;
    let mut words = Vec::new();
    words
        .try_reserve_exact(num_words_usize)
        .map_err(|_| format!("PDB: unable to allocate {what}"))?;
    for _ in 0..num_words_usize {
        words.push(reader.read_u32(what)?);
    }
    for (word_index, &word) in words.iter().enumerate() {
        if word == 0 {
            continue;
        }
        let mut bits = word;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            let index = (word_index as u64) * 32 + u64::from(bit);
            if index >= u64::from(capacity) {
                return Err(format!(
                    "PDB: {what} contains bit {index} beyond capacity {capacity}"
                ));
            }
            bits &= bits - 1;
        }
    }
    Ok(words)
}

fn bit_count(words: &[u32]) -> u64 {
    words.iter().map(|word| u64::from(word.count_ones())).sum()
}

fn bitsets_intersect(left: &[u32], right: &[u32]) -> bool {
    left.iter()
        .zip(right.iter())
        .any(|(left_word, right_word)| left_word & right_word != 0)
}

struct NamedStreamMapSummary {
    value: Value,
    entries: Vec<(u32, String)>,
    truncated: bool,
}

fn parse_named_stream_map(
    reader: &mut Reader<'_>,
    stream_count: usize,
) -> Result<NamedStreamMapSummary, String> {
    let buffer_size = reader.read_u32("named stream string buffer size")?;
    let buffer_size_usize = usize::try_from(buffer_size)
        .map_err(|_| "PDB: named stream string buffer too large".to_string())?;
    let buffer = reader.read_bytes(buffer_size_usize, "named stream string buffer")?;

    let table_size = reader.read_u32("named stream hash table size")?;
    let capacity = reader.read_u32("named stream hash table capacity")?;
    if capacity == 0 {
        return Err("PDB: named stream hash table capacity is zero".to_string());
    }
    if u64::from(table_size) > max_hash_load(capacity) {
        return Err(format!(
            "PDB: named stream hash table size {table_size} exceeds capacity {capacity}"
        ));
    }
    let present = read_sparse_bitvector(reader, capacity, "named stream present bitmap")?;
    let deleted = read_sparse_bitvector(reader, capacity, "named stream deleted bitmap")?;
    if bitsets_intersect(&present, &deleted) {
        return Err(
            "PDB: named stream hash table present and deleted bitmaps intersect".to_string(),
        );
    }
    if bit_count(&present) != u64::from(table_size) {
        return Err(format!(
            "PDB: named stream hash table present bitmap count {} does not match size {table_size}",
            bit_count(&present)
        ));
    }

    let mut entries = Vec::new();
    entries
        .try_reserve_exact(table_size as usize)
        .map_err(|_| "PDB: unable to allocate named stream entries".to_string())?;
    for _ in 0..table_size {
        let offset = reader.read_u32("named stream name offset")?;
        let stream_index = reader.read_u32("named stream index")?;
        let offset_usize = usize::try_from(offset)
            .map_err(|_| "PDB: named stream name offset overflow".to_string())?;
        let name_bytes = cstring_at(buffer, offset_usize)?;
        if stream_index as usize >= stream_count {
            return Err(format!(
                "PDB: named stream {:?} has index {stream_index}, out of range for {stream_count} streams",
                String::from_utf8_lossy(name_bytes)
            ));
        }
        entries.push((
            stream_index,
            String::from_utf8_lossy(name_bytes).into_owned(),
        ));
    }
    entries.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
    });
    let truncated = entries.len() > MAX_NAMED_STREAMS_OUTPUT;
    if truncated {
        entries.truncate(MAX_NAMED_STREAMS_OUTPUT);
    }
    let ni_mac = reader.read_u32("named stream ni_mac")?;

    let named_streams: Vec<Value> = entries
        .iter()
        .map(|(stream_index, name)| {
            json!({
                "name": name,
                "stream_index": stream_index,
            })
        })
        .collect();
    let value = json!({
        "capacity": capacity,
        "size": table_size,
        "string_buffer_bytes": buffer_size,
        "string_buffer_sha256": sha256_hex(buffer),
        "ni_mac": ni_mac,
        "named_streams": named_streams,
        "named_streams_truncated": truncated,
    });
    Ok(NamedStreamMapSummary {
        value,
        entries,
        truncated,
    })
}

struct PdbInfoSummary {
    value: Value,
    named_streams: Vec<(u32, String)>,
    contains_id_stream: bool,
    truncated: bool,
}

fn pdb_info_version_label(version: u32) -> Option<&'static str> {
    match version {
        PDB_INFO_VC70 => Some("VC70"),
        PDB_INFO_VC80 => Some("VC80"),
        PDB_INFO_VC110 => Some("VC110"),
        PDB_INFO_VC140 => Some("VC140"),
        _ => None,
    }
}

fn parse_pdb_info_stream(data: &[u8], stream_count: usize) -> Result<PdbInfoSummary, String> {
    let mut reader = Reader::new(data);
    let version = reader.read_u32("PDB info version")?;
    let version_label = pdb_info_version_label(version)
        .ok_or_else(|| format!("PDB: info stream: unsupported implementation version {version}"))?;
    let signature_timestamp = reader.read_u32("PDB info signature")?;
    let age = reader.read_u32("PDB info age")?;
    let guid_bytes = reader.read_bytes(16, "PDB info GUID")?;
    let guid = format_guid(guid_bytes)?;

    let named_map = parse_named_stream_map(&mut reader, stream_count)?;
    if !reader.remaining().is_multiple_of(4) {
        return Err(format!(
            "PDB: info stream has {} trailing bytes after feature signatures",
            reader.remaining()
        ));
    }
    let mut features = Vec::new();
    let mut contains_id_stream = false;
    while reader.remaining() > 0 {
        let signature = reader.read_u32("PDB info feature signature")?;
        let label = match signature {
            FEATURE_CV110 => {
                contains_id_stream = true;
                "VC110".to_string()
            }
            FEATURE_CV140 => {
                contains_id_stream = true;
                "VC140".to_string()
            }
            FEATURE_NO_TYPE_MERGE => "NoTypeMerge".to_string(),
            FEATURE_MINIMAL_DEBUG_INFO => "MinimalDebugInfo".to_string(),
            _ => format!("0x{signature:08x}"),
        };
        features.push(Value::String(label));
    }

    let value = json!({
        "stream_index": 1,
        "version": version,
        "version_label": version_label,
        "signature_timestamp": signature_timestamp,
        "age": age,
        "guid": guid,
        "named_stream_map": named_map.value,
        "features": features,
        "contains_id_stream": contains_id_stream,
    });
    Ok(PdbInfoSummary {
        value,
        named_streams: named_map.entries,
        contains_id_stream,
        truncated: named_map.truncated,
    })
}

fn machine_label(machine: u16) -> &'static str {
    match machine {
        0x014c => "x86",
        0x8664 => "amd64",
        0x01c0 => "arm",
        0x01c4 => "armnt",
        0xaa64 => "arm64",
        0x0200 => "ia64",
        _ => "unknown",
    }
}

fn dbi_version_label(version: u32) -> &'static str {
    match version {
        930803 => "VC41",
        19960307 => "V50",
        19970606 => "V60",
        19990903 => "V70",
        20091201 => "V110",
        _ => "unknown",
    }
}

fn nonnegative_size(value: i32, what: &str) -> Result<usize, String> {
    if value < 0 {
        return Err(format!("PDB: DBI: {what} has negative size {value}"));
    }
    usize::try_from(value).map_err(|_| format!("PDB: DBI: {what} size is too large"))
}

fn debug_header_type_name(index: usize) -> String {
    DEBUG_HEADER_TYPES
        .get(index)
        .map(|name| (*name).to_string())
        .unwrap_or_else(|| format!("unknown_{index}"))
}

struct ModuleSummary {
    value: Value,
    count: usize,
    truncated: bool,
}

fn parse_module_substream(substream: &[u8], stream_count: usize) -> Result<ModuleSummary, String> {
    let mut reader = Reader::new(substream);
    let mut items = Vec::new();
    let mut total_modules = 0usize;
    let mut truncated = false;
    while reader.remaining() > 0 {
        if total_modules >= MAX_MODULES_PARSE {
            truncated = true;
            break;
        }
        let record_start = reader.position();
        let header = reader.read_bytes(64, "module info header")?;
        let flags = slice_u16_at(header, 32)?;
        let stream_index = slice_u16_at(header, 34)?;
        let sym_bytes = slice_u32_at(header, 36)?;
        let c11_bytes = slice_u32_at(header, 40)?;
        let c13_bytes = slice_u32_at(header, 44)?;
        let source_file_count = slice_u16_at(header, 48)?;
        if stream_index != INVALID_STREAM_INDEX && stream_index as usize >= stream_count {
            return Err(format!(
                "PDB: DBI: module {total_modules} stream index {stream_index} out of range for {stream_count} streams"
            ));
        }
        let module_name = String::from_utf8_lossy(reader.read_cstr("module name")?).into_owned();
        let object_file =
            String::from_utf8_lossy(reader.read_cstr("module object file name")?).into_owned();
        let consumed = reader
            .position()
            .checked_sub(record_start)
            .ok_or_else(|| "PDB: DBI: module record position underflow".to_string())?;
        let aligned = align_to_4(consumed)
            .ok_or_else(|| "PDB: DBI: module record length overflow".to_string())?;
        let padding = aligned.saturating_sub(consumed);
        if padding > 0 {
            reader.skip(padding, "module info padding")?;
        }
        if items.len() < MAX_MODULES_OUTPUT {
            items.push(json!({
                "module": module_name,
                "object_file": object_file,
                "stream_index": stream_index,
                "flags": flags,
                "has_ec": flags & 0x0002 != 0,
                "type_server_index": flags >> 8,
                "sym_bytes": sym_bytes,
                "c11_bytes": c11_bytes,
                "c13_bytes": c13_bytes,
                "source_file_count": source_file_count,
            }));
        } else {
            truncated = true;
        }
        total_modules += 1;
    }
    let value = json!({
        "count": total_modules as u64,
        "items": items,
        "truncated": truncated,
    });
    Ok(ModuleSummary {
        value,
        count: total_modules,
        truncated,
    })
}

fn parse_file_info_substream(
    substream: &[u8],
    module_count: usize,
) -> Result<(Value, bool), String> {
    if substream.is_empty() {
        return Ok((json!({"present": false}), false));
    }
    let mut reader = Reader::new(substream);
    let num_modules = reader.read_u16("file info module count")? as usize;
    let num_source_files_declared = reader.read_u16("file info source file count")?;
    for _ in 0..num_modules {
        reader.read_u16("file info module index")?;
    }
    let mut file_counts = Vec::new();
    file_counts
        .try_reserve_exact(num_modules)
        .map_err(|_| "PDB: DBI: unable to allocate file counts".to_string())?;
    let mut computed_source_files = 0u64;
    for _ in 0..num_modules {
        let count = u64::from(reader.read_u16("file info module file count")?);
        computed_source_files = computed_source_files
            .checked_add(count)
            .ok_or_else(|| "PDB: DBI: source file count overflow".to_string())?;
        file_counts.push(count);
    }
    let offsets_bytes = computed_source_files
        .checked_mul(4)
        .ok_or_else(|| "PDB: DBI: file name offset array overflow".to_string())?;
    let offsets_bytes_usize = usize::try_from(offsets_bytes)
        .map_err(|_| "PDB: DBI: file name offset array too large".to_string())?;
    if offsets_bytes_usize > reader.remaining() {
        return Err(format!(
            "PDB: DBI: file info offset array requires {offsets_bytes_usize} bytes, {} available",
            reader.remaining()
        ));
    }
    let names_start = reader
        .position()
        .checked_add(offsets_bytes_usize)
        .ok_or_else(|| "PDB: DBI: file info names offset overflow".to_string())?;
    let names_buffer = substream
        .get(names_start..)
        .ok_or_else(|| "PDB: DBI: file info names buffer out of range".to_string())?;
    let source_file_count_usize = usize::try_from(computed_source_files)
        .map_err(|_| "PDB: DBI: source file count too large".to_string())?;
    let mut source_files = Vec::new();
    let mut truncated = source_file_count_usize > MAX_SOURCE_FILES_OUTPUT;
    for index in 0..source_file_count_usize {
        let offset = reader.read_u32("file name offset")?;
        let offset_usize = usize::try_from(offset)
            .map_err(|_| "PDB: DBI: file name offset overflow".to_string())?;
        if offset_usize >= names_buffer.len() {
            return Err(format!(
                "PDB: DBI: file name offset {offset_usize} out of range for {} byte names buffer",
                names_buffer.len()
            ));
        }
        if index < MAX_SOURCE_FILES_OUTPUT {
            let name = cstring_at(names_buffer, offset_usize)?;
            source_files.push(Value::String(String::from_utf8_lossy(name).into_owned()));
        } else {
            truncated = true;
        }
    }
    let module_count_matches = module_count == num_modules;
    let value = json!({
        "present": true,
        "num_modules": num_modules as u64,
        "module_count_matches_modules": module_count_matches,
        "declared_source_files": num_source_files_declared,
        "source_file_count": computed_source_files,
        "source_files": source_files,
        "source_files_truncated": truncated,
    });
    Ok((value, truncated))
}

fn parse_section_contributions(substream: &[u8]) -> Result<(Value, bool), String> {
    if substream.is_empty() {
        return Ok((json!({"present": false}), false));
    }
    let version = slice_u32_at(substream, 0)?;
    let (version_label, entry_size) = match version {
        DBI_SEC_CONTRIB_VER60 => ("ver60", 28usize),
        DBI_SEC_CONTRIB_V2 => ("v2", 32usize),
        other => {
            return Err(format!(
                "PDB: DBI: unsupported section contribution version 0x{other:08x}"
            ));
        }
    };
    let entries = substream
        .get(4..)
        .ok_or_else(|| "PDB: DBI: truncated section contribution substream".to_string())?;
    if !entries.len().is_multiple_of(entry_size) {
        return Err(format!(
            "PDB: DBI: section contribution bytes {} are not a multiple of entry size {entry_size}",
            entries.len()
        ));
    }
    let count = entries.len() / entry_size;
    let mut total_bytes = 0i64;
    let mut sections: BTreeMap<u16, (u64, i64)> = BTreeMap::new();
    for entry in entries.chunks_exact(entry_size) {
        let section = slice_u16_at(entry, 0)?;
        let size = slice_i32_at(entry, 8)?;
        total_bytes = total_bytes.saturating_add(i64::from(size));
        let aggregate = sections.entry(section).or_insert((0, 0));
        aggregate.0 = aggregate.0.saturating_add(1);
        aggregate.1 = aggregate.1.saturating_add(i64::from(size));
    }
    let sections_truncated = sections.len() > MAX_SECTIONS_OUTPUT;
    let section_values: Vec<Value> = sections
        .into_iter()
        .take(MAX_SECTIONS_OUTPUT)
        .map(|(section, (count, bytes))| {
            json!({
                "section": section,
                "count": count,
                "bytes": bytes,
            })
        })
        .collect();
    let value = json!({
        "present": true,
        "version": version,
        "version_label": version_label,
        "count": count as u64,
        "total_bytes": total_bytes,
        "sections": section_values,
        "sections_truncated": sections_truncated,
    });
    Ok((value, sections_truncated))
}

fn take_substream<'a>(
    data: &'a [u8],
    offset: &mut usize,
    size: usize,
    what: &str,
) -> Result<&'a [u8], String> {
    let end = offset
        .checked_add(size)
        .ok_or_else(|| format!("PDB: DBI: {what} substream offset overflow"))?;
    let slice = data
        .get(*offset..end)
        .ok_or_else(|| format!("PDB: DBI: {what} substream is truncated"))?;
    *offset = end;
    Ok(slice)
}

struct DbiSummary {
    value: Value,
    truncated: bool,
}

fn parse_dbi_stream(data: &[u8], stream_count: usize) -> Result<DbiSummary, String> {
    let mut reader = Reader::new(data);
    let version_signature = reader.read_i32("DBI version signature")?;
    if version_signature != -1 {
        return Err(format!(
            "PDB: DBI: invalid version signature {version_signature} (expected -1)"
        ));
    }
    let version_header = reader.read_u32("DBI version")?;
    if version_header < PDB_DBI_V70 {
        return Err(format!(
            "PDB: DBI: unsupported version {version_header} (minimum is {PDB_DBI_V70})"
        ));
    }
    let age = reader.read_u32("DBI age")?;
    let global_symbol_stream_index = reader.read_u16("DBI global symbol stream index")?;
    let build_number = reader.read_u16("DBI build number")?;
    let public_symbol_stream_index = reader.read_u16("DBI public symbol stream index")?;
    let pdb_dll_version = reader.read_u16("DBI PDB DLL version")?;
    let sym_record_stream_index = reader.read_u16("DBI symbol record stream index")?;
    let pdb_dll_rbld = reader.read_u16("DBI PDB DLL rebuild")?;
    let modi_size_raw = reader.read_i32("DBI module info size")?;
    let sec_contr_size_raw = reader.read_i32("DBI section contribution size")?;
    let sec_map_size_raw = reader.read_i32("DBI section map size")?;
    let file_info_size_raw = reader.read_i32("DBI file info size")?;
    let type_server_size_raw = reader.read_i32("DBI type server map size")?;
    let mfc_type_server_index = reader.read_u32("DBI MFC type server index")?;
    let dbg_header_size_raw = reader.read_i32("DBI optional debug header size")?;
    let ec_size_raw = reader.read_i32("DBI EC substream size")?;
    let flags = reader.read_u16("DBI flags")?;
    let machine_type = reader.read_u16("DBI machine type")?;
    let reserved = reader.read_u32("DBI reserved field")?;

    let modi_size = nonnegative_size(modi_size_raw, "module info")?;
    let sec_contr_size = nonnegative_size(sec_contr_size_raw, "section contribution")?;
    let sec_map_size = nonnegative_size(sec_map_size_raw, "section map")?;
    let file_info_size = nonnegative_size(file_info_size_raw, "file info")?;
    let type_server_size = nonnegative_size(type_server_size_raw, "type server map")?;
    let dbg_header_size = nonnegative_size(dbg_header_size_raw, "optional debug header")?;
    let ec_size = nonnegative_size(ec_size_raw, "EC")?;

    if !modi_size.is_multiple_of(4)
        || !sec_contr_size.is_multiple_of(4)
        || !sec_map_size.is_multiple_of(4)
        || !file_info_size.is_multiple_of(4)
        || !type_server_size.is_multiple_of(4)
    {
        return Err("PDB: DBI: substream size is not 4-byte aligned".to_string());
    }
    if !dbg_header_size.is_multiple_of(2) {
        return Err("PDB: DBI: optional debug header size is not even".to_string());
    }
    let total_substreams = [
        modi_size,
        sec_contr_size,
        sec_map_size,
        file_info_size,
        type_server_size,
        dbg_header_size,
        ec_size,
    ]
    .into_iter()
    .try_fold(0u64, |accumulator, size| {
        accumulator.checked_add(size as u64)
    })
    .ok_or_else(|| "PDB: DBI: substream size total overflow".to_string())?;
    let total_stream_size = 64u64
        .checked_add(total_substreams)
        .ok_or_else(|| "PDB: DBI: stream size overflow".to_string())?;
    if total_stream_size != data.len() as u64 {
        return Err(format!(
            "PDB: DBI: stream length {} does not match header + substream sizes ({total_stream_size})",
            data.len()
        ));
    }

    let mut offset = 64usize;
    let modi = take_substream(data, &mut offset, modi_size, "module info")?;
    let sec_contr = take_substream(data, &mut offset, sec_contr_size, "section contribution")?;
    let sec_map = take_substream(data, &mut offset, sec_map_size, "section map")?;
    let file_info = take_substream(data, &mut offset, file_info_size, "file info")?;
    let type_server = take_substream(data, &mut offset, type_server_size, "type server map")?;
    let ec = take_substream(data, &mut offset, ec_size, "EC")?;
    let dbg_header = take_substream(data, &mut offset, dbg_header_size, "debug header")?;

    let modules = parse_module_substream(modi, stream_count)?;
    let section_contributions = parse_section_contributions(sec_contr)?;
    let file_info_value = parse_file_info_substream(file_info, modules.count)?;

    for (name, index) in [
        ("global symbol", global_symbol_stream_index),
        ("public symbol", public_symbol_stream_index),
        ("symbol record", sym_record_stream_index),
    ] {
        if index != INVALID_STREAM_INDEX && index as usize >= stream_count {
            return Err(format!(
                "PDB: DBI: {name} stream index {index} out of range for {stream_count} streams"
            ));
        }
    }

    let dbg_entry_count = dbg_header.len() / 2;
    let dbg_truncated = dbg_entry_count > MAX_DEBUG_HEADER_ENTRIES;
    let mut debug_header = Vec::new();
    for index in 0..dbg_entry_count.min(MAX_DEBUG_HEADER_ENTRIES) {
        let stream_index = slice_u16_at(dbg_header, index * 2)?;
        if stream_index != INVALID_STREAM_INDEX && stream_index as usize >= stream_count {
            return Err(format!(
                "PDB: DBI: optional debug header stream index {stream_index} out of range for {stream_count} streams"
            ));
        }
        let stream_value = if stream_index == INVALID_STREAM_INDEX {
            Value::Null
        } else {
            Value::from(stream_index)
        };
        debug_header.push(json!({
            "type": debug_header_type_name(index),
            "stream_index": stream_value,
        }));
    }

    let build_major = (build_number & 0x7F00) >> 8;
    let build_minor = build_number & 0x00FF;
    let new_version_format = build_number & 0x8000 != 0;
    let truncated =
        modules.truncated || section_contributions.1 || file_info_value.1 || dbg_truncated;

    let value = json!({
        "stream_index": 3,
        "version_signature": version_signature,
        "version": version_header,
        "version_label": dbi_version_label(version_header),
        "age": age,
        "build_number": build_number,
        "build_major": build_major,
        "build_minor": build_minor,
        "new_version_format": new_version_format,
        "global_symbol_stream_index": global_symbol_stream_index,
        "public_symbol_stream_index": public_symbol_stream_index,
        "symbol_record_stream_index": sym_record_stream_index,
        "pdb_dll_version": pdb_dll_version,
        "pdb_dll_rbld": pdb_dll_rbld,
        "mfc_type_server_index": mfc_type_server_index,
        "reserved": reserved,
        "flags": {
            "raw": flags,
            "incremental_linking": flags & 0x0001 != 0,
            "stripped": flags & 0x0002 != 0,
            "has_ctypes": flags & 0x0004 != 0,
        },
        "machine_type": machine_type,
        "machine_label": machine_label(machine_type),
        "substream_sizes": {
            "module_info": modi_size as u64,
            "section_contributions": sec_contr_size as u64,
            "section_map": sec_map_size as u64,
            "file_info": file_info_size as u64,
            "type_server_map": type_server_size as u64,
            "ec": ec_size as u64,
            "optional_debug_header": dbg_header_size as u64,
        },
        "section_map_sha256": sha256_hex(sec_map),
        "type_server_map_sha256": sha256_hex(type_server),
        "ec_sha256": sha256_hex(ec),
        "modules": modules.value,
        "section_contributions": section_contributions.0,
        "file_info": file_info_value.0,
        "debug_header": debug_header,
        "debug_header_truncated": dbg_truncated,
    });
    Ok(DbiSummary { value, truncated })
}

fn tpi_version_label(version: u32) -> Option<&'static str> {
    match version {
        PDB_TPI_V40 => Some("V40"),
        PDB_TPI_V41 => Some("V41"),
        PDB_TPI_V50 => Some("V50"),
        PDB_TPI_V70 => Some("V70"),
        PDB_TPI_V80 => Some("V80"),
        _ => None,
    }
}

fn cv_kind_name(kind: u16) -> Option<&'static str> {
    match kind {
        0x000e => Some("LF_LABEL"),
        0x1001 => Some("LF_MODIFIER"),
        0x1002 => Some("LF_POINTER"),
        0x1008 => Some("LF_PROCEDURE"),
        0x1009 => Some("LF_MFUNCTION"),
        0x1201 => Some("LF_ARGLIST"),
        0x1203 => Some("LF_FIELDLIST"),
        0x1205 => Some("LF_BITFIELD"),
        0x1206 => Some("LF_METHODLIST"),
        0x1503 => Some("LF_ARRAY"),
        0x1504 => Some("LF_CLASS"),
        0x1505 => Some("LF_STRUCTURE"),
        0x1506 => Some("LF_UNION"),
        0x1507 => Some("LF_ENUM"),
        0x1519 => Some("LF_INTERFACE"),
        0x1601 => Some("LF_FUNC_ID"),
        0x1602 => Some("LF_MFUNC_ID"),
        0x1603 => Some("LF_BUILDINFO"),
        0x1604 => Some("LF_SUBSTR_LIST"),
        0x1605 => Some("LF_STRING_ID"),
        0x1606 => Some("LF_UDT_SRC_LINE"),
        0x1607 => Some("LF_UDT_MOD_SRC_LINE"),
        _ => None,
    }
}

fn cv_primitive_type_name(index: u32) -> Option<String> {
    if index >= 0x1000 {
        return None;
    }
    let base_name = match index & 0xff {
        0x00 => "none",
        0x01 => "abs",
        0x02 => "segment",
        0x03 => "void",
        0x04 => "currency",
        0x05 => "basic_string",
        0x06 => "far_basic_string",
        0x07 => "not_translated",
        0x08 => "hresult",
        0x10 => "int8",
        0x11 => "int16",
        0x12 => "int32",
        0x13 => "int64",
        0x14 => "int128",
        0x20 => "uint8",
        0x21 => "uint16",
        0x22 => "uint32",
        0x23 => "uint64",
        0x24 => "uint128",
        0x30 => "bool8",
        0x31 => "bool16",
        0x32 => "bool32",
        0x33 => "bool64",
        0x34 => "bool128",
        0x40 => "float32",
        0x41 => "float64",
        0x42 => "float80",
        0x43 => "float128",
        0x44 => "float48",
        0x45 => "float32pp",
        0x46 => "float16",
        0x50 => "complex32",
        0x51 => "complex64",
        0x52 => "complex80",
        0x53 => "complex128",
        0x60 => "bit",
        0x61 => "pascal_char",
        0x62 => "bool32ff",
        0x68 => "int8",
        0x69 => "uint8",
        0x70 => "char",
        0x71 => "wchar",
        0x72 => "int16",
        0x73 => "uint16",
        0x74 => "int32",
        0x75 => "uint32",
        0x76 => "int64",
        0x77 => "uint64",
        0x78 => "int128",
        0x79 => "uint128",
        0x7a => "char16",
        0x7b => "char32",
        0x7c => "char8",
        _ => return None,
    };
    let mode = (index >> 8) & 0x7;
    if mode == 0 {
        Some(base_name.to_string())
    } else {
        let mode_name = match mode {
            1 => "near16_ptr",
            2 => "far16_ptr",
            3 => "huge16_ptr",
            4 => "near32_ptr",
            5 => "far32_ptr",
            6 => "near64_ptr",
            _ => "near128_ptr",
        };
        Some(format!("{mode_name}({base_name})"))
    }
}

fn insert_cv_primitive_name(map: &mut Map<String, Value>, key: &str, type_index: u32) {
    if let Some(name) = cv_primitive_type_name(type_index) {
        map.insert(key.to_string(), Value::String(name));
    }
}

fn consume_cv_padding(reader: &mut Reader<'_>, what: &str) -> Result<(), String> {
    while let Some(&first) = reader.remaining_slice().first() {
        if first < 0xf0 {
            break;
        }
        let first = reader.read_u8(what)?;
        let total = if first == 0xf0 {
            1usize
        } else {
            usize::from(first & 0x0f)
        };
        if total == 0 {
            return Err(format!("PDB: {what}: invalid CodeView padding"));
        }
        if total > 1 {
            let extra = reader.read_bytes(total - 1, what)?;
            if extra.iter().any(|byte| *byte < 0xf0) {
                return Err(format!("PDB: {what}: invalid CodeView padding byte"));
            }
        }
    }
    Ok(())
}

fn parse_cv_numeric(reader: &mut Reader<'_>, what: &str) -> Result<Value, String> {
    let leaf = reader.read_u16(what)?;
    if leaf < 0x8000 {
        return Ok(Value::from(leaf));
    }
    match leaf {
        0x8000 => {
            let value = reader.read_i8(what)?;
            Ok(Value::from(i64::from(value)))
        }
        0x8001 => {
            let value = reader.read_i16(what)?;
            Ok(Value::from(i64::from(value)))
        }
        0x8002 => Ok(Value::from(reader.read_u16(what)?)),
        0x8003 => {
            let value = reader.read_i32(what)?;
            Ok(Value::from(i64::from(value)))
        }
        0x8004 => Ok(Value::from(reader.read_u32(what)?)),
        0x8009 => Ok(Value::from(reader.read_i64(what)?)),
        0x800a => Ok(Value::from(reader.read_u64(what)?)),
        0x8005 | 0x8006 | 0x8007 | 0x8008 | 0x800b | 0x800c | 0x800d | 0x800e | 0x800f | 0x8017
        | 0x8018 | 0x801c => {
            let (name, length) = match leaf {
                0x8005 => ("LF_REAL32", 4usize),
                0x8006 => ("LF_REAL64", 8),
                0x8007 => ("LF_REAL80", 10),
                0x8008 => ("LF_REAL128", 16),
                0x800b => ("LF_REAL48", 6),
                0x800c => ("LF_COMPLEX32", 8),
                0x800d => ("LF_COMPLEX64", 16),
                0x800e => ("LF_COMPLEX80", 20),
                0x800f => ("LF_COMPLEX128", 32),
                0x8017 => ("LF_OCTWORD", 16),
                0x8018 => ("LF_UOCTWORD", 16),
                _ => ("LF_REAL16", 2),
            };
            let bytes = reader.read_bytes(length, what)?;
            Ok(json!({
                "numeric_kind": name,
                "hex": hex_lower(bytes),
            }))
        }
        0x8010 => {
            let length = reader.read_u16(what)? as usize;
            if length > 4096 {
                return Err(format!("PDB: {what}: CodeView varstring too large"));
            }
            let bytes = reader.read_bytes(length, what)?;
            Ok(json!({
                "numeric_kind": "LF_VARSTRING",
                "hex": hex_lower(bytes),
            }))
        }
        other => Err(format!(
            "PDB: {what}: unsupported CodeView numeric leaf 0x{other:04x}"
        )),
    }
}

fn cv_calling_convention_label(value: u8) -> &'static str {
    match value {
        0x00 => "near_c",
        0x01 => "far_c",
        0x02 => "near_pascal",
        0x03 => "far_pascal",
        0x04 => "near_fast",
        0x05 => "far_fast",
        0x07 => "near_stdcall",
        0x08 => "far_stdcall",
        0x09 => "near_syscall",
        0x0a => "far_syscall",
        0x0b => "thiscall",
        0x0c => "mips_call",
        0x0d => "generic",
        0x0e => "alpha_call",
        0x0f => "ppc_call",
        0x10 => "sh_call",
        0x11 => "arm_call",
        0x12 => "am33_call",
        0x13 => "tri_call",
        0x14 => "sh5_call",
        0x15 => "m32r_call",
        0x16 => "clr_call",
        0x17 => "inline",
        0x18 => "near_vectorcall",
        0x19 => "swift",
        _ => "unknown",
    }
}

fn cv_properties_json(properties: u16) -> Value {
    json!({
        "raw": properties,
        "packed": properties & 0x0001 != 0,
        "constructors": properties & 0x0002 != 0,
        "overloaded_operators": properties & 0x0004 != 0,
        "nested": properties & 0x0008 != 0,
        "contains_nested_types": properties & 0x0010 != 0,
        "overloaded_assignment": properties & 0x0020 != 0,
        "overloaded_casting": properties & 0x0040 != 0,
        "forward_reference": properties & 0x0080 != 0,
        "scoped": properties & 0x0100 != 0,
        "has_unique_name": properties & 0x0200 != 0,
        "sealed": properties & 0x0400 != 0,
        "hfa": (properties >> 11) & 0x3,
        "intrinsic": properties & 0x2000 != 0,
        "mocom": (properties >> 14) & 0x3,
    })
}

fn cv_access_label(attributes: u16) -> &'static str {
    match attributes & 0x0003 {
        1 => "private",
        2 => "protected",
        3 => "public",
        _ => "none",
    }
}

fn cv_method_properties_label(attributes: u16) -> &'static str {
    match (attributes >> 2) & 0x7 {
        0 => "vanilla",
        1 => "virtual",
        2 => "static",
        3 => "friend",
        4 => "introducing_virtual",
        5 => "pure_virtual",
        6 => "pure_introducing_virtual",
        _ => "unknown",
    }
}

fn cv_is_intro_virtual(attributes: u16) -> bool {
    matches!((attributes >> 2) & 0x7, 4 | 6)
}

fn cv_pointer_kind_label(kind: u32) -> &'static str {
    match kind & 0x1f {
        0x00 => "near16",
        0x01 => "far16",
        0x02 => "huge16",
        0x03 => "based_on_segment",
        0x04 => "based_on_value",
        0x05 => "based_on_segment_value",
        0x06 => "based_on_address",
        0x07 => "based_on_segment_address",
        0x08 => "based_on_type",
        0x09 => "based_on_self",
        0x0a => "near32",
        0x0b => "far32",
        0x0c => "near64",
        _ => "unknown",
    }
}

fn cv_pointer_mode_label(mode: u32) -> &'static str {
    match mode & 0x7 {
        0 => "pointer",
        1 => "lvalue_reference",
        2 => "pointer_to_data_member",
        3 => "pointer_to_member_function",
        4 => "rvalue_reference",
        _ => "unknown",
    }
}

fn cv_read_cstring(reader: &mut Reader<'_>, what: &str) -> Result<String, String> {
    let bytes = reader.read_cstr(what)?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn decode_cv_modifier(reader: &mut Reader<'_>) -> Result<Value, String> {
    let modified_type = reader.read_u32("CodeView modifier type")?;
    let modifiers = reader.read_u16("CodeView modifier flags")?;
    let mut map = Map::new();
    map.insert("modified_type".to_string(), Value::from(modified_type));
    insert_cv_primitive_name(&mut map, "modified_type_name", modified_type);
    map.insert("modifiers".to_string(), Value::from(modifiers));
    map.insert("constant".to_string(), Value::Bool(modifiers & 0x0001 != 0));
    map.insert("volatile".to_string(), Value::Bool(modifiers & 0x0002 != 0));
    map.insert(
        "unaligned".to_string(),
        Value::Bool(modifiers & 0x0004 != 0),
    );
    Ok(Value::Object(map))
}

fn decode_cv_pointer(reader: &mut Reader<'_>) -> Result<Value, String> {
    let referent_type = reader.read_u32("CodeView pointer referent")?;
    let attributes = reader.read_u32("CodeView pointer attributes")?;
    let pointer_kind = attributes & 0x1f;
    let pointer_mode = (attributes >> 5) & 0x7;
    let mut map = Map::new();
    map.insert("referent_type".to_string(), Value::from(referent_type));
    insert_cv_primitive_name(&mut map, "referent_type_name", referent_type);
    map.insert("attributes".to_string(), Value::from(attributes));
    map.insert(
        "pointer_kind".to_string(),
        Value::String(cv_pointer_kind_label(pointer_kind).to_string()),
    );
    map.insert(
        "pointer_mode".to_string(),
        Value::String(cv_pointer_mode_label(pointer_mode).to_string()),
    );
    map.insert(
        "is_flat32".to_string(),
        Value::Bool(attributes & 0x0100 != 0),
    );
    map.insert(
        "volatile".to_string(),
        Value::Bool(attributes & 0x0200 != 0),
    );
    map.insert(
        "constant".to_string(),
        Value::Bool(attributes & 0x0400 != 0),
    );
    map.insert(
        "unaligned".to_string(),
        Value::Bool(attributes & 0x0800 != 0),
    );
    map.insert(
        "restrict".to_string(),
        Value::Bool(attributes & 0x1000 != 0),
    );
    map.insert(
        "size_bytes".to_string(),
        Value::from((attributes >> 13) & 0x3f),
    );
    map.insert(
        "mocom".to_string(),
        Value::Bool(attributes & 0x0004_0000 != 0),
    );
    map.insert(
        "lref".to_string(),
        Value::Bool(attributes & 0x0008_0000 != 0),
    );
    map.insert(
        "rref".to_string(),
        Value::Bool(attributes & 0x0010_0000 != 0),
    );
    if matches!(pointer_mode, 2 | 3) {
        let containing_class = reader.read_u32("CodeView pointer containing class")?;
        let mut member = Map::new();
        member.insert(
            "containing_class".to_string(),
            Value::from(containing_class),
        );
        insert_cv_primitive_name(&mut member, "containing_class_name", containing_class);
        map.insert("member_pointer".to_string(), Value::Object(member));
    }
    Ok(Value::Object(map))
}

fn decode_cv_procedure(reader: &mut Reader<'_>, is_member: bool) -> Result<Value, String> {
    let return_type = reader.read_u32("CodeView procedure return type")?;
    let class_type = if is_member {
        Some(reader.read_u32("CodeView member function class type")?)
    } else {
        None
    };
    let this_type = if is_member {
        Some(reader.read_u32("CodeView member function this type")?)
    } else {
        None
    };
    let combined_attributes = reader.read_u16("CodeView procedure attributes")?;
    let parameter_count = reader.read_u16("CodeView procedure parameter count")?;
    let argument_list = reader.read_u32("CodeView procedure argument list")?;
    let this_adjustment = if is_member {
        Some(reader.read_i32("CodeView member function this adjustment")?)
    } else {
        None
    };
    let calling_convention = (combined_attributes & 0xff) as u8;
    let function_attributes = (combined_attributes >> 8) as u8;
    let mut map = Map::new();
    map.insert("return_type".to_string(), Value::from(return_type));
    insert_cv_primitive_name(&mut map, "return_type_name", return_type);
    if let Some(class_type) = class_type {
        map.insert("class_type".to_string(), Value::from(class_type));
    }
    if let Some(this_type) = this_type {
        map.insert("this_type".to_string(), Value::from(this_type));
        insert_cv_primitive_name(&mut map, "this_type_name", this_type);
    }
    map.insert(
        "calling_convention".to_string(),
        Value::from(calling_convention),
    );
    map.insert(
        "calling_convention_name".to_string(),
        Value::String(cv_calling_convention_label(calling_convention).to_string()),
    );
    map.insert(
        "function_attributes".to_string(),
        Value::from(function_attributes),
    );
    map.insert(
        "returns_udt_by_value".to_string(),
        Value::Bool(function_attributes & 0x01 != 0),
    );
    map.insert(
        "is_constructor".to_string(),
        Value::Bool(function_attributes & 0x02 != 0),
    );
    map.insert(
        "constructor_with_virtual_bases".to_string(),
        Value::Bool(function_attributes & 0x04 != 0),
    );
    map.insert("parameter_count".to_string(), Value::from(parameter_count));
    map.insert("argument_list".to_string(), Value::from(argument_list));
    if let Some(this_adjustment) = this_adjustment {
        map.insert("this_adjustment".to_string(), Value::from(this_adjustment));
    }
    Ok(Value::Object(map))
}

fn decode_cv_array(reader: &mut Reader<'_>) -> Result<Value, String> {
    let element_type = reader.read_u32("CodeView array element type")?;
    let index_type = reader.read_u32("CodeView array index type")?;
    let mut dimensions = Vec::new();
    loop {
        if dimensions.len() >= MAX_TPI_ARRAY_DIMENSIONS {
            return Err("PDB: CodeView array dimension limit exceeded".to_string());
        }
        let dimension = parse_cv_numeric(reader, "CodeView array dimension")?;
        dimensions.push(dimension);
        let Some(&next) = reader.remaining_slice().first() else {
            return Err("PDB: CodeView array dimensions are unterminated".to_string());
        };
        if next == 0 {
            reader.read_u8("CodeView array dimensions terminator")?;
            break;
        }
    }
    let mut map = Map::new();
    map.insert("element_type".to_string(), Value::from(element_type));
    insert_cv_primitive_name(&mut map, "element_type_name", element_type);
    map.insert("index_type".to_string(), Value::from(index_type));
    insert_cv_primitive_name(&mut map, "index_type_name", index_type);
    map.insert("dimensions".to_string(), Value::Array(dimensions));
    Ok(Value::Object(map))
}

fn decode_cv_bitfield(reader: &mut Reader<'_>) -> Result<Value, String> {
    let underlying_type = reader.read_u32("CodeView bitfield type")?;
    let bit_length = reader.read_u8("CodeView bitfield length")?;
    let bit_position = reader.read_u8("CodeView bitfield position")?;
    let mut map = Map::new();
    map.insert("underlying_type".to_string(), Value::from(underlying_type));
    insert_cv_primitive_name(&mut map, "underlying_type_name", underlying_type);
    map.insert("bit_length".to_string(), Value::from(bit_length));
    map.insert("bit_position".to_string(), Value::from(bit_position));
    Ok(Value::Object(map))
}

fn decode_cv_arglist(reader: &mut Reader<'_>, label: &str) -> Result<Value, String> {
    let count = reader.read_u32(label)?;
    let count_usize = usize::try_from(count)
        .map_err(|_| "PDB: CodeView argument list count too large".to_string())?;
    if count_usize > reader.remaining() / 4 {
        return Err("PDB: CodeView argument list is truncated".to_string());
    }
    let stored = count_usize.min(MAX_TPI_ARGLIST_ENTRIES);
    let mut arguments = Vec::with_capacity(stored);
    for _ in 0..stored {
        arguments.push(Value::from(reader.read_u32(label)?));
    }
    let skip_count = count_usize.saturating_sub(stored);
    if skip_count > 0 {
        reader.skip(skip_count * 4, label)?;
    }
    let truncated = count_usize > stored;
    let mut map = Map::new();
    map.insert("count".to_string(), Value::from(count));
    map.insert("arguments".to_string(), Value::Array(arguments));
    map.insert("truncated".to_string(), Value::Bool(truncated));
    Ok(Value::Object(map))
}

fn decode_cv_class_like(reader: &mut Reader<'_>, kind: u16) -> Result<Value, String> {
    let member_count = reader.read_u16("CodeView class member count")?;
    let properties = reader.read_u16("CodeView class properties")?;
    let record_kind = match kind {
        0x1504 => "class",
        0x1505 => "structure",
        0x1519 => "interface",
        0x1506 => "union",
        0x1507 => "enumeration",
        _ => "unknown",
    };
    if kind == 0x1507 {
        let underlying_type = reader.read_u32("CodeView enum underlying type")?;
        let field_list = reader.read_u32("CodeView enum field list")?;
        let name = cv_read_cstring(reader, "CodeView enum name")?;
        let unique_name = if properties & 0x0200 != 0 {
            Some(cv_read_cstring(reader, "CodeView enum unique name")?)
        } else {
            None
        };
        let mut map = Map::new();
        map.insert(
            "record_kind".to_string(),
            Value::String(record_kind.to_string()),
        );
        map.insert("member_count".to_string(), Value::from(member_count));
        map.insert("properties".to_string(), cv_properties_json(properties));
        map.insert("underlying_type".to_string(), Value::from(underlying_type));
        insert_cv_primitive_name(&mut map, "underlying_type_name", underlying_type);
        map.insert("field_list".to_string(), Value::from(field_list));
        map.insert("name".to_string(), Value::String(name));
        map.insert(
            "unique_name".to_string(),
            unique_name.map(Value::String).unwrap_or(Value::Null),
        );
        return Ok(Value::Object(map));
    }
    let field_list = reader.read_u32("CodeView class field list")?;
    let (derived_from, vshape) = if kind == 0x1506 {
        (None, None)
    } else {
        (
            Some(reader.read_u32("CodeView class derived from")?),
            Some(reader.read_u32("CodeView class vshape")?),
        )
    };
    let size = parse_cv_numeric(reader, "CodeView class size")?;
    let name = cv_read_cstring(reader, "CodeView class name")?;
    let unique_name = if properties & 0x0200 != 0 {
        Some(cv_read_cstring(reader, "CodeView class unique name")?)
    } else {
        None
    };
    let mut map = Map::new();
    map.insert(
        "record_kind".to_string(),
        Value::String(record_kind.to_string()),
    );
    map.insert("member_count".to_string(), Value::from(member_count));
    map.insert("properties".to_string(), cv_properties_json(properties));
    map.insert("field_list".to_string(), Value::from(field_list));
    if let Some(derived_from) = derived_from {
        map.insert("derived_from".to_string(), Value::from(derived_from));
    }
    if let Some(vshape) = vshape {
        map.insert("vshape".to_string(), Value::from(vshape));
    }
    map.insert("size".to_string(), size);
    map.insert("name".to_string(), Value::String(name));
    map.insert(
        "unique_name".to_string(),
        unique_name.map(Value::String).unwrap_or(Value::Null),
    );
    Ok(Value::Object(map))
}

fn decode_cv_fieldlist_member(leaf: u16, reader: &mut Reader<'_>) -> Result<Value, String> {
    match leaf {
        0x1400 | 0x151a => {
            let attributes = reader.read_u16("CodeView base class attributes")?;
            let base_type = reader.read_u32("CodeView base class type")?;
            let offset = parse_cv_numeric(reader, "CodeView base class offset")?;
            Ok(json!({
                "kind": if leaf == 0x1400 { "base_class" } else { "base_interface" },
                "attributes": attributes,
                "access": cv_access_label(attributes),
                "type": base_type,
                "offset": offset,
            }))
        }
        0x1401 | 0x1402 => {
            let attributes = reader.read_u16("CodeView virtual base attributes")?;
            let base_type = reader.read_u32("CodeView virtual base type")?;
            let vbptr_type = reader.read_u32("CodeView virtual base pointer type")?;
            let vbpoff = parse_cv_numeric(reader, "CodeView virtual base pointer offset")?;
            let vboff = parse_cv_numeric(reader, "CodeView virtual base offset")?;
            Ok(json!({
                "kind": if leaf == 0x1401 { "virtual_base_class" } else { "indirect_virtual_base_class" },
                "attributes": attributes,
                "access": cv_access_label(attributes),
                "type": base_type,
                "vbptr_type": vbptr_type,
                "vbpoff": vbpoff,
                "vboff": vboff,
            }))
        }
        0x1404 | 0x1409 => {
            let _padding = reader.read_u16("CodeView fieldlist padding")?;
            let member_type = reader.read_u32("CodeView fieldlist type")?;
            Ok(json!({
                "kind": if leaf == 0x1404 { "index" } else { "vfunctab" },
                "type": member_type,
            }))
        }
        0x1502 => {
            let attributes = reader.read_u16("CodeView enumerate attributes")?;
            let value = parse_cv_numeric(reader, "CodeView enumerate value")?;
            let name = cv_read_cstring(reader, "CodeView enumerate name")?;
            Ok(json!({
                "kind": "enumerate",
                "attributes": attributes,
                "access": cv_access_label(attributes),
                "value": value,
                "name": name,
            }))
        }
        0x150d => {
            let attributes = reader.read_u16("CodeView member attributes")?;
            let member_type = reader.read_u32("CodeView member type")?;
            let offset = parse_cv_numeric(reader, "CodeView member offset")?;
            let name = cv_read_cstring(reader, "CodeView member name")?;
            let mut map = Map::new();
            map.insert("kind".to_string(), Value::String("member".to_string()));
            map.insert("attributes".to_string(), Value::from(attributes));
            map.insert(
                "access".to_string(),
                Value::String(cv_access_label(attributes).to_string()),
            );
            map.insert("type".to_string(), Value::from(member_type));
            insert_cv_primitive_name(&mut map, "type_name", member_type);
            map.insert("offset".to_string(), offset);
            map.insert("name".to_string(), Value::String(name));
            Ok(Value::Object(map))
        }
        0x150e => {
            let attributes = reader.read_u16("CodeView static member attributes")?;
            let member_type = reader.read_u32("CodeView static member type")?;
            let name = cv_read_cstring(reader, "CodeView static member name")?;
            let mut map = Map::new();
            map.insert(
                "kind".to_string(),
                Value::String("static_member".to_string()),
            );
            map.insert("attributes".to_string(), Value::from(attributes));
            map.insert(
                "access".to_string(),
                Value::String(cv_access_label(attributes).to_string()),
            );
            map.insert("type".to_string(), Value::from(member_type));
            insert_cv_primitive_name(&mut map, "type_name", member_type);
            map.insert("name".to_string(), Value::String(name));
            Ok(Value::Object(map))
        }
        0x150f => {
            let count = reader.read_u16("CodeView method overload count")?;
            let method_list = reader.read_u32("CodeView method list")?;
            let name = cv_read_cstring(reader, "CodeView method name")?;
            Ok(json!({
                "kind": "method",
                "overload_count": count,
                "method_list": method_list,
                "name": name,
            }))
        }
        0x1511 => {
            let attributes = reader.read_u16("CodeView one method attributes")?;
            let method_type = reader.read_u32("CodeView one method type")?;
            let vtable_offset = if cv_is_intro_virtual(attributes) {
                Some(reader.read_u32("CodeView one method vtable offset")?)
            } else {
                None
            };
            let name = cv_read_cstring(reader, "CodeView one method name")?;
            let mut map = Map::new();
            map.insert("kind".to_string(), Value::String("one_method".to_string()));
            map.insert("attributes".to_string(), Value::from(attributes));
            map.insert(
                "access".to_string(),
                Value::String(cv_access_label(attributes).to_string()),
            );
            map.insert(
                "method_properties".to_string(),
                Value::String(cv_method_properties_label(attributes).to_string()),
            );
            map.insert("method_type".to_string(), Value::from(method_type));
            map.insert(
                "vtable_offset".to_string(),
                vtable_offset.map(Value::from).unwrap_or(Value::Null),
            );
            map.insert("name".to_string(), Value::String(name));
            Ok(Value::Object(map))
        }
        0x1510 | 0x1512 => {
            let (attributes, nested_type) = if leaf == 0x1512 {
                (
                    reader.read_u16("CodeView nested type attributes")?,
                    reader.read_u32("CodeView nested type")?,
                )
            } else {
                let _padding = reader.read_u16("CodeView nested type padding")?;
                (0u16, reader.read_u32("CodeView nested type")?)
            };
            let name = cv_read_cstring(reader, "CodeView nested type name")?;
            Ok(json!({
                "kind": "nested_type",
                "attributes": attributes,
                "access": cv_access_label(attributes),
                "type": nested_type,
                "name": name,
            }))
        }
        other => Err(format!(
            "PDB: CodeView: unsupported fieldlist member 0x{other:04x}"
        )),
    }
}

fn decode_cv_fieldlist(payload: &[u8]) -> Result<Value, String> {
    let mut reader = Reader::new(payload);
    let mut members = Vec::new();
    let mut continuation = None;
    let mut truncated = false;
    while !reader.is_empty() {
        if members.len() >= MAX_TPI_FIELDLIST_MEMBERS {
            truncated = true;
            break;
        }
        let leaf = reader.read_u16("CodeView fieldlist member kind")?;
        if leaf == 0x1404 {
            let continuation_type = reader.read_u32("CodeView fieldlist continuation")?;
            continuation = Some(continuation_type);
        } else {
            let member = decode_cv_fieldlist_member(leaf, &mut reader)?;
            members.push(member);
        }
        consume_cv_padding(&mut reader, "CodeView fieldlist padding")?;
    }
    Ok(json!({
        "members": members,
        "members_truncated": truncated,
        "continuation": continuation.map(Value::from).unwrap_or(Value::Null),
    }))
}

fn decode_cv_methodlist(payload: &[u8]) -> Result<Value, String> {
    let mut reader = Reader::new(payload);
    let mut methods = Vec::new();
    let mut truncated = false;
    while !reader.is_empty() {
        if methods.len() >= MAX_TPI_METHODLIST_ENTRIES {
            truncated = true;
            break;
        }
        let attributes = reader.read_u16("CodeView methodlist attributes")?;
        let _padding = reader.read_u16("CodeView methodlist padding")?;
        let method_type = reader.read_u32("CodeView methodlist type")?;
        let vtable_offset = if cv_is_intro_virtual(attributes) {
            Some(reader.read_u32("CodeView methodlist vtable offset")?)
        } else {
            None
        };
        methods.push(json!({
            "attributes": attributes,
            "access": cv_access_label(attributes),
            "method_properties": cv_method_properties_label(attributes),
            "method_type": method_type,
            "vtable_offset": vtable_offset.map(Value::from).unwrap_or(Value::Null),
        }));
        consume_cv_padding(&mut reader, "CodeView methodlist padding")?;
    }
    Ok(json!({
        "method_count": methods.len() as u64,
        "methods": methods,
        "truncated": truncated,
    }))
}

fn decode_cv_id_record(kind: u16, reader: &mut Reader<'_>) -> Option<Result<Value, String>> {
    let result = match kind {
        0x1601 => (|| -> Result<Value, String> {
            let scope_id = reader.read_u32("CodeView func id scope")?;
            let function_type = reader.read_u32("CodeView func id type")?;
            let name = cv_read_cstring(reader, "CodeView func id name")?;
            Ok(json!({
                "scope_id": scope_id,
                "function_type": function_type,
                "name": name,
            }))
        })(),
        0x1602 => (|| -> Result<Value, String> {
            let parent_type = reader.read_u32("CodeView mfunc id parent")?;
            let function_type = reader.read_u32("CodeView mfunc id type")?;
            let name = cv_read_cstring(reader, "CodeView mfunc id name")?;
            Ok(json!({
                "parent_type": parent_type,
                "function_type": function_type,
                "name": name,
            }))
        })(),
        0x1603 => (|| -> Result<Value, String> {
            let count = reader.read_u16("CodeView buildinfo count")? as usize;
            if count > reader.remaining() / 4 {
                return Err("PDB: CodeView buildinfo is truncated".to_string());
            }
            let stored = count.min(MAX_TPI_BUILDINFO_ENTRIES);
            let mut items = Vec::with_capacity(stored);
            for _ in 0..stored {
                items.push(Value::from(reader.read_u32("CodeView buildinfo item")?));
            }
            if count > stored {
                reader.skip((count - stored) * 4, "CodeView buildinfo items")?;
            }
            Ok(json!({
                "count": count as u64,
                "items": items,
                "truncated": count > stored,
            }))
        })(),
        0x1604 => decode_cv_arglist(reader, "CodeView substring list"),
        0x1605 => (|| -> Result<Value, String> {
            let id = reader.read_u32("CodeView string id")?;
            let text = cv_read_cstring(reader, "CodeView string id text")?;
            Ok(json!({
                "id": id,
                "text": text,
            }))
        })(),
        0x1606 => (|| -> Result<Value, String> {
            let udt = reader.read_u32("CodeView udt src line type")?;
            let source = reader.read_u32("CodeView udt src line source")?;
            let line = reader.read_u32("CodeView udt src line")?;
            Ok(json!({
                "udt": udt,
                "source": source,
                "line": line,
            }))
        })(),
        0x1607 => (|| -> Result<Value, String> {
            let udt = reader.read_u32("CodeView udt mod src line type")?;
            let source = reader.read_u32("CodeView udt mod src line source")?;
            let line = reader.read_u32("CodeView udt mod src line")?;
            let module = reader.read_u16("CodeView udt mod src line module")?;
            Ok(json!({
                "udt": udt,
                "source": source,
                "line": line,
                "module": module,
            }))
        })(),
        _ => return None,
    };
    Some(result)
}

fn decode_codeview_record(kind: u16, payload: &[u8]) -> Result<Value, String> {
    if kind == 0x1203 {
        return decode_cv_fieldlist(payload);
    }
    if kind == 0x1206 {
        return decode_cv_methodlist(payload);
    }
    let mut reader = Reader::new(payload);
    let summary = match kind {
        0x000e => {
            let mode = reader.read_u16("CodeView label mode")?;
            json!({"mode": mode})
        }
        0x1001 => decode_cv_modifier(&mut reader)?,
        0x1002 => decode_cv_pointer(&mut reader)?,
        0x1008 => decode_cv_procedure(&mut reader, false)?,
        0x1009 => decode_cv_procedure(&mut reader, true)?,
        0x1201 => decode_cv_arglist(&mut reader, "CodeView argument list")?,
        0x1205 => decode_cv_bitfield(&mut reader)?,
        0x1503 => decode_cv_array(&mut reader)?,
        0x1504 | 0x1505 | 0x1506 | 0x1507 | 0x1519 => decode_cv_class_like(&mut reader, kind)?,
        0x1601..=0x1607 => match decode_cv_id_record(kind, &mut reader) {
            Some(result) => result?,
            None => return Err(format!("PDB: CodeView: unsupported record 0x{kind:04x}")),
        },
        other => {
            return Err(format!(
                "PDB: CodeView: unsupported type record 0x{other:04x}"
            ));
        }
    };
    consume_cv_padding(&mut reader, "CodeView record padding")?;
    if !reader.is_empty() {
        return Err(format!(
            "PDB: CodeView: {} record has {} trailing bytes",
            cv_kind_name(kind).unwrap_or("unknown"),
            reader.remaining()
        ));
    }
    Ok(summary)
}

fn cv_summaries_digest(summaries: &[Value]) -> String {
    let mut bytes = Vec::new();
    for summary in summaries {
        let serialized = match serde_json::to_string(summary) {
            Ok(text) => text,
            Err(_) => "null".to_string(),
        };
        bytes.extend_from_slice(&(serialized.len() as u64).to_le_bytes());
        bytes.extend_from_slice(serialized.as_bytes());
    }
    sha256_hex(&bytes)
}

fn parse_tpi_stream(
    data: &[u8],
    stream_index: usize,
    stream_sizes: &[Option<u32>],
    label: &str,
) -> Result<Value, String> {
    let prefix = format!("PDB: {label}");
    if data.len() < 56 {
        return Err(format!(
            "{prefix}: truncated header (need 56 bytes, have {})",
            data.len()
        ));
    }
    let mut reader = Reader::new(data);
    let version = reader.read_u32(&format!("{label} version"))?;
    let version_label = tpi_version_label(version)
        .ok_or_else(|| format!("{prefix}: unsupported version {version}"))?;
    let header_size = reader.read_u32(&format!("{label} header size"))?;
    if header_size != 56 {
        return Err(format!(
            "{prefix}: invalid header size {header_size} (expected 56)"
        ));
    }
    let type_index_begin = reader.read_u32(&format!("{label} type index begin"))?;
    let type_index_end = reader.read_u32(&format!("{label} type index end"))?;
    if type_index_end < type_index_begin {
        return Err(format!(
            "{prefix}: type index range {type_index_begin}..{type_index_end} is inverted"
        ));
    }
    let record_bytes = reader.read_u32(&format!("{label} record bytes"))?;
    let hash_stream_index = reader.read_u16(&format!("{label} hash stream index"))?;
    let hash_aux_stream_index = reader.read_u16(&format!("{label} hash aux stream index"))?;
    let hash_key_size = reader.read_u32(&format!("{label} hash key size"))?;
    let num_hash_buckets = reader.read_u32(&format!("{label} hash bucket count"))?;
    let hash_value_offset = reader.read_i32(&format!("{label} hash value offset"))?;
    let hash_value_length = reader.read_u32(&format!("{label} hash value length"))?;
    let index_offset_offset = reader.read_i32(&format!("{label} index offset buffer offset"))?;
    let index_offset_length = reader.read_u32(&format!("{label} index offset buffer length"))?;
    let hash_adj_offset = reader.read_i32(&format!("{label} hash adjuster offset"))?;
    let hash_adj_length = reader.read_u32(&format!("{label} hash adjuster length"))?;

    let record_bytes_usize = usize::try_from(record_bytes)
        .map_err(|_| format!("{prefix}: record byte count too large"))?;
    let record_end = 56usize
        .checked_add(record_bytes_usize)
        .ok_or_else(|| format!("{prefix}: record range overflow"))?;
    let record_data = data
        .get(56..record_end)
        .ok_or_else(|| format!("{prefix}: record substream is truncated"))?;
    let trailing_bytes = data.len().saturating_sub(record_end);

    let mut record_kinds: BTreeMap<u16, u64> = BTreeMap::new();
    let mut record_count = 0u64;
    let mut decoded_record_count = 0u64;
    let mut malformed_record_count = 0u64;
    let mut unknown_record_count = 0u64;
    let mut decode_skipped_count = 0u64;
    let mut record_summaries = Vec::new();
    let mut record_summaries_truncated = false;
    let mut cursor = 0usize;
    while cursor < record_data.len() {
        if record_data.len() - cursor < 4 {
            return Err(format!(
                "{prefix}: truncated record header at record byte offset {cursor}"
            ));
        }
        let record_len = slice_u16_at(record_data, cursor)?;
        if record_len < 2 {
            return Err(format!(
                "{prefix}: invalid record length {record_len} at record byte offset {cursor}"
            ));
        }
        let total_len = usize::from(record_len)
            .checked_add(2)
            .ok_or_else(|| format!("{prefix}: record length overflow"))?;
        if total_len > record_data.len() - cursor {
            return Err(format!(
                "{prefix}: record at byte offset {cursor} needs {total_len} bytes, {} available",
                record_data.len() - cursor
            ));
        }
        let kind = slice_u16_at(record_data, cursor + 2)?;
        let count = record_kinds.entry(kind).or_insert(0);
        *count = count.saturating_add(1);
        if let Some(kind_name) = cv_kind_name(kind) {
            if record_summaries.len() < MAX_TPI_RECORD_SUMMARIES {
                let payload = record_data
                    .get(cursor + 4..cursor + total_len)
                    .ok_or_else(|| format!("{prefix}: invalid record payload range"))?;
                let record_sha256 = sha256_hex(payload);
                let type_index = u64::from(type_index_begin).saturating_add(record_count);
                match decode_codeview_record(kind, payload) {
                    Ok(summary) => {
                        decoded_record_count = decoded_record_count.saturating_add(1);
                        record_summaries.push(json!({
                            "type_index": type_index,
                            "kind": format!("0x{kind:04x}"),
                            "kind_name": kind_name,
                            "record_sha256": record_sha256,
                            "summary": summary,
                        }));
                    }
                    Err(error) => {
                        malformed_record_count = malformed_record_count.saturating_add(1);
                        record_summaries.push(json!({
                            "type_index": type_index,
                            "kind": format!("0x{kind:04x}"),
                            "kind_name": kind_name,
                            "record_sha256": record_sha256,
                            "malformed": true,
                            "error": error,
                        }));
                    }
                }
            } else {
                decode_skipped_count = decode_skipped_count.saturating_add(1);
                record_summaries_truncated = true;
            }
        } else {
            unknown_record_count = unknown_record_count.saturating_add(1);
        }
        record_count = record_count.saturating_add(1);
        cursor += total_len;
    }
    let declared_type_count = u64::from(type_index_end - type_index_begin);
    let records_sha256 = sha256_hex(record_data);
    let record_summaries_sha256 = cv_summaries_digest(&record_summaries);

    let hash_stream_present = hash_stream_index != INVALID_STREAM_INDEX;
    if hash_stream_present {
        let hash_index = hash_stream_index as usize;
        if hash_index >= stream_sizes.len() {
            return Err(format!(
                "{prefix}: hash stream index {hash_stream_index} out of range for {} streams",
                stream_sizes.len()
            ));
        }
        let hash_stream_size = stream_sizes
            .get(hash_index)
            .and_then(|size| *size)
            .map(u64::from)
            .unwrap_or(0);
        for (name, offset, length) in [
            ("hash value", hash_value_offset, hash_value_length),
            ("index offset", index_offset_offset, index_offset_length),
            ("hash adjuster", hash_adj_offset, hash_adj_length),
        ] {
            if length == 0 {
                continue;
            }
            if offset < 0 {
                return Err(format!(
                    "{prefix}: {name} buffer has negative offset {offset}"
                ));
            }
            let end = u64::try_from(offset)
                .ok()
                .and_then(|value| value.checked_add(u64::from(length)))
                .ok_or_else(|| format!("{prefix}: {name} buffer range overflow"))?;
            if end > hash_stream_size {
                return Err(format!(
                    "{prefix}: {name} buffer range {offset}..{end} exceeds hash stream size {hash_stream_size}"
                ));
            }
        }
        let hash_value_count = u64::from(hash_value_length / 4);
        if !hash_value_length.is_multiple_of(4)
            || (hash_value_count != 0 && hash_value_count != record_count)
        {
            return Err(format!(
                "{prefix}: hash value count {hash_value_count} does not match record count {record_count}"
            ));
        }
    }
    if hash_aux_stream_index != INVALID_STREAM_INDEX
        && hash_aux_stream_index as usize >= stream_sizes.len()
    {
        return Err(format!(
            "{prefix}: hash aux stream index {hash_aux_stream_index} out of range for {} streams",
            stream_sizes.len()
        ));
    }

    let record_kind_values = record_kinds
        .into_iter()
        .map(|(kind, count)| (format!("0x{kind:04x}"), Value::from(count)))
        .collect::<Map<String, Value>>();

    Ok(json!({
        "stream_index": stream_index as u64,
        "version": version,
        "version_label": version_label,
        "header_size": header_size,
        "type_index_begin": type_index_begin,
        "type_index_end": type_index_end,
        "declared_type_count": declared_type_count,
        "record_bytes": record_bytes,
        "record_count": record_count,
        "record_count_matches_range": record_count == declared_type_count,
        "records_sha256": records_sha256,
        "record_kinds": Value::Object(record_kind_values),
        "decoded_record_count": decoded_record_count,
        "malformed_record_count": malformed_record_count,
        "unknown_record_count": unknown_record_count,
        "decode_skipped_count": decode_skipped_count,
        "record_summaries_truncated": record_summaries_truncated,
        "record_summaries_sha256": record_summaries_sha256,
        "record_summaries": record_summaries,
        "hash_stream_index": hash_stream_index,
        "hash_aux_stream_index": hash_aux_stream_index,
        "hash_stream_present": hash_stream_present,
        "hash_key_size": hash_key_size,
        "num_hash_buckets": num_hash_buckets,
        "hash_value_buffer": {
            "offset": i64::from(hash_value_offset),
            "length": hash_value_length,
        },
        "index_offset_buffer": {
            "offset": i64::from(index_offset_offset),
            "length": index_offset_length,
        },
        "hash_adj_buffer": {
            "offset": i64::from(hash_adj_offset),
            "length": hash_adj_length,
        },
        "trailing_bytes": trailing_bytes as u64,
    }))
}

fn parse_names_stream(data: &[u8]) -> Result<(Value, bool), String> {
    let mut reader = Reader::new(data);
    let signature = reader.read_u32("names signature")?;
    if signature != NAMES_STRING_TABLE_SIGNATURE {
        return Err(format!(
            "PDB: names: invalid hash table signature 0x{signature:08x}"
        ));
    }
    let hash_version = reader.read_u32("names hash version")?;
    if hash_version != 1 && hash_version != 2 {
        return Err(format!(
            "PDB: names: unsupported hash version {hash_version}"
        ));
    }
    let byte_size = reader.read_u32("names string buffer size")?;
    let byte_size_usize = usize::try_from(byte_size)
        .map_err(|_| "PDB: names: string buffer size too large".to_string())?;
    let string_buffer = reader.read_bytes(byte_size_usize, "names string buffer")?;
    let mut strings = Vec::new();
    let mut string_count = 0u64;
    let mut strings_truncated = false;
    if !string_buffer.is_empty() {
        if string_buffer.last() != Some(&0) {
            return Err("PDB: names: string buffer is not NUL-terminated".to_string());
        }
        let mut start = 0usize;
        while start < string_buffer.len() {
            let rest = string_buffer
                .get(start..)
                .ok_or_else(|| "PDB: names: string buffer offset overflow".to_string())?;
            let Some(relative_end) = rest.iter().position(|&byte| byte == 0) else {
                return Err("PDB: names: unterminated string in string buffer".to_string());
            };
            let end = start
                .checked_add(relative_end)
                .ok_or_else(|| "PDB: names: string offset overflow".to_string())?;
            if end > start {
                string_count = string_count.saturating_add(1);
                if strings.len() < MAX_NAMES_STRINGS {
                    let value = string_buffer
                        .get(start..end)
                        .ok_or_else(|| "PDB: names: string range out of bounds".to_string())?;
                    strings.push(Value::String(String::from_utf8_lossy(value).into_owned()));
                } else {
                    strings_truncated = true;
                }
            }
            start = end
                .checked_add(1)
                .ok_or_else(|| "PDB: names: string position overflow".to_string())?;
        }
    }

    let bucket_count = reader.read_u32("names hash bucket count")?;
    let bucket_count_usize = usize::try_from(bucket_count)
        .map_err(|_| "PDB: names: hash bucket count too large".to_string())?;
    let bucket_bytes = bucket_count_usize
        .checked_mul(4)
        .ok_or_else(|| "PDB: names: hash bucket array overflow".to_string())?;
    if bucket_bytes > reader.remaining() {
        return Err(format!(
            "PDB: names: hash table truncated (need {bucket_bytes} bytes for ids, {} available)",
            reader.remaining()
        ));
    }
    for _ in 0..bucket_count_usize {
        let id = reader.read_u32("names hash bucket id")?;
        if id != 0 {
            let id_usize = usize::try_from(id)
                .map_err(|_| "PDB: names: hash bucket id overflow".to_string())?;
            if id_usize >= byte_size_usize {
                return Err(format!(
                    "PDB: names: hash bucket id {id} exceeds string buffer size {byte_size_usize}"
                ));
            }
        }
    }
    let name_count = reader.read_u32("names name count")?;
    if !reader.is_empty() {
        return Err(format!(
            "PDB: names: stream has {} trailing bytes",
            reader.remaining()
        ));
    }

    let value = json!({
        "present": true,
        "signature": signature,
        "hash_version": hash_version,
        "byte_size": byte_size,
        "string_count": string_count,
        "strings": strings,
        "strings_truncated": strings_truncated,
        "bucket_count": bucket_count,
        "name_count": name_count,
        "string_buffer_sha256": sha256_hex(string_buffer),
    });
    Ok((value, strings_truncated))
}

fn find_named_stream(entries: &[(u32, String)], name: &str) -> Option<u32> {
    entries
        .iter()
        .find(|(_, entry_name)| entry_name == name)
        .map(|(index, _)| *index)
}

fn fixed_stream_name(index: usize, contains_id_stream: bool) -> Option<&'static str> {
    match index {
        0 => Some("old_msf_directory"),
        1 => Some("pdb_info"),
        2 => Some("tpi"),
        3 => Some("dbi"),
        4 if contains_id_stream => Some("ipi"),
        _ => None,
    }
}

fn stream_digest(
    bytes: &[u8],
    container: &Msf7Container,
    stream_index: usize,
    budget_remaining: &mut u64,
) -> Result<(Option<String>, bool), String> {
    let stream = container
        .streams
        .get(stream_index)
        .ok_or_else(|| format!("PDB: stream {stream_index} does not exist"))?;
    let Some(size) = stream.size else {
        return Ok((None, false));
    };
    let size_u64 = u64::from(size);
    if size_u64 > *budget_remaining {
        return Ok((None, true));
    }
    let mut remaining = size as usize;
    let mut hasher = Sha256::new();
    for &block in &stream.blocks {
        if remaining == 0 {
            break;
        }
        let slice = container.block_slice(bytes, block)?;
        let take = remaining.min(slice.len());
        hasher.update(&slice[..take]);
        remaining -= take;
    }
    if remaining != 0 {
        return Err(format!("PDB: stream {stream_index} is truncated"));
    }
    *budget_remaining = budget_remaining.saturating_sub(size_u64);
    let digest = hasher.finalize();
    Ok((Some(hex_lower(&digest)), false))
}

fn msf7_streams_json(
    bytes: &[u8],
    container: &Msf7Container,
    info: &PdbInfoSummary,
) -> Result<(Vec<Value>, bool, bool), String> {
    let mut names: BTreeMap<u32, String> = BTreeMap::new();
    for (index, name) in &info.named_streams {
        names.entry(*index).or_insert_with(|| name.clone());
    }
    let mut budget = stream_digest_budget(bytes.len());
    let mut rows = Vec::new();
    let mut streams_truncated = container.streams.len() > MAX_STREAMS_OUTPUT;
    let mut digests_truncated = false;
    for (index, stream) in container.streams.iter().enumerate() {
        if index >= MAX_STREAMS_OUTPUT {
            streams_truncated = true;
            break;
        }
        let name = names
            .get(&(index as u32))
            .cloned()
            .or_else(|| fixed_stream_name(index, info.contains_id_stream).map(str::to_string));
        let (digest, digest_truncated) = stream_digest(bytes, container, index, &mut budget)?;
        digests_truncated |= digest_truncated;
        let size_value = stream.size.map(Value::from).unwrap_or(Value::Null);
        rows.push(json!({
            "index": index as u64,
            "name": name,
            "size": size_value,
            "block_count": stream.blocks.len() as u64,
            "sha256": digest,
            "digest_truncated": digest_truncated,
        }));
    }
    Ok((rows, streams_truncated, digests_truncated))
}

fn parse_msf7(bytes: &[u8]) -> Result<Value, String> {
    let container = parse_msf7_container(bytes)?;

    if !container.stream_present(1) {
        return Err("PDB: missing PDB info stream (stream 1)".to_string());
    }
    let info_data = container.stream_data(bytes, 1)?;
    let info = parse_pdb_info_stream(&info_data, container.streams.len())?;

    let stream_sizes: Vec<Option<u32>> =
        container.streams.iter().map(|stream| stream.size).collect();

    let dbi = if container.stream_present(3) {
        let dbi_data = container.stream_data(bytes, 3)?;
        Some(parse_dbi_stream(&dbi_data, container.streams.len())?)
    } else {
        None
    };
    let tpi = if container.stream_present(2) {
        let tpi_data = container.stream_data(bytes, 2)?;
        Some(parse_tpi_stream(&tpi_data, 2, &stream_sizes, "TPI")?)
    } else {
        None
    };
    let ipi = if info.contains_id_stream && container.stream_present(4) {
        let ipi_data = container.stream_data(bytes, 4)?;
        Some(parse_tpi_stream(&ipi_data, 4, &stream_sizes, "IPI")?)
    } else {
        None
    };
    let names = match find_named_stream(&info.named_streams, "/names") {
        Some(index) => {
            let stream_index = index as usize;
            if stream_index >= container.streams.len() {
                return Err(format!(
                    "PDB: /names stream index {index} out of range for {} streams",
                    container.streams.len()
                ));
            }
            let names_data = container.stream_data(bytes, stream_index)?;
            Some(parse_names_stream(&names_data)?)
        }
        None => None,
    };
    let link_info = find_named_stream(&info.named_streams, "/LinkInfo").map(|index| {
        let stream = container.streams.get(index as usize);
        let size = stream
            .and_then(|entry| entry.size)
            .map(Value::from)
            .unwrap_or(Value::Null);
        json!({
            "stream_index": index,
            "size": size,
        })
    });

    let (stream_rows, streams_truncated, digests_truncated) =
        msf7_streams_json(bytes, &container, &info)?;
    let directory_blocks_truncated = container.directory_blocks.len() > MAX_DIRECTORY_BLOCKS_OUTPUT;
    let directory_blocks: Vec<Value> = container
        .directory_blocks
        .iter()
        .take(MAX_DIRECTORY_BLOCKS_OUTPUT)
        .map(|&block| Value::from(block))
        .collect();

    let names_truncated = names.as_ref().is_some_and(|(_, truncated)| *truncated);
    let dbi_truncated = dbi.as_ref().is_some_and(|summary| summary.truncated);
    let truncated = info.truncated
        || names_truncated
        || dbi_truncated
        || directory_blocks_truncated
        || streams_truncated
        || digests_truncated;

    Ok(json!({
        "format": "pdb",
        "container": {
            "msf_version": "7.00",
            "magic": "Microsoft C/C++ MSF 7.00",
            "block_size": container.block_size,
            "free_block_map_block": container.active_fpm,
            "block_count": container.num_blocks,
            "available_blocks": container.available_blocks,
            "block_count_matches_file": container.available_blocks == container.num_blocks,
            "directory_bytes": container.directory_bytes,
            "unknown": container.unknown,
            "block_map_addr": container.block_map_addr,
            "block_map_page_count": container.block_map_page_count as u64,
            "fpm_intervals": container.fpm_intervals,
            "fpm_free_blocks": container.fpm_free_blocks,
            "fpm_used_blocks": container.fpm_used_blocks,
            "fpm_sha256": container.fpm_sha256,
            "directory_block_count": container.directory_blocks.len() as u64,
            "directory_blocks": directory_blocks,
            "directory_blocks_truncated": directory_blocks_truncated,
            "directory_sha256": container.directory_sha256,
            "stream_count": container.streams.len() as u64,
            "streams": stream_rows,
            "streams_truncated": streams_truncated,
            "stream_digests_truncated": digests_truncated,
            "file_size": bytes.len() as u64,
        },
        "pdb_info": info.value,
        "dbi": dbi.map(|summary| summary.value),
        "tpi": tpi,
        "ipi": ipi,
        "names": names.map(|(value, _)| value),
        "link_info": link_info,
        "truncated": truncated,
        "scope": {
            "codeview_type_records_decoded": tpi.is_some(),
            "codeview_type_record_summary_limit": MAX_TPI_RECORD_SUMMARIES as u64,
            "module_symbol_records_decoded": false,
        },
    }))
}

struct Msf2Stream {
    size: Option<u32>,
    pages: Vec<u16>,
}

fn msf2_page_slice(
    bytes: &[u8],
    page_size: u32,
    page: u16,
    num_pages: u16,
) -> Result<&[u8], String> {
    if page >= num_pages {
        return Err(format!(
            "PDB: MSF 2.00 page {page} out of range ({num_pages} pages)"
        ));
    }
    let page_size = page_size as usize;
    let start = (page as usize)
        .checked_mul(page_size)
        .ok_or_else(|| "PDB: MSF 2.00 page offset overflow".to_string())?;
    let end = start
        .checked_add(page_size)
        .ok_or_else(|| "PDB: MSF 2.00 page offset overflow".to_string())?;
    bytes
        .get(start..end)
        .ok_or_else(|| format!("PDB: MSF 2.00 truncated page {page}"))
}

fn msf2_stream_byte(
    bytes: &[u8],
    page_size: u32,
    num_pages: u16,
    stream: &Msf2Stream,
    index: usize,
    offset: usize,
) -> Result<u8, String> {
    let page_size_usize = page_size as usize;
    let page_index = offset / page_size_usize;
    let within = offset % page_size_usize;
    let page = stream
        .pages
        .get(page_index)
        .copied()
        .ok_or_else(|| format!("PDB: MSF 2.00 stream {index} payload offset out of range"))?;
    let slice = msf2_page_slice(bytes, page_size, page, num_pages)?;
    slice
        .get(within)
        .copied()
        .ok_or_else(|| format!("PDB: MSF 2.00 stream {index} payload byte out of range"))
}

fn msf2_stream_payload_summary(
    bytes: &[u8],
    page_size: u32,
    num_pages: u16,
    stream: &Msf2Stream,
    index: usize,
) -> Result<Value, String> {
    let Some(size) = stream.size else {
        return Ok(json!({
            "sampled_prefix_bytes": 0,
            "prefix_hex": "",
            "prefix_nonzero_bytes": 0,
            "sampled_suffix_bytes": 0,
            "suffix_hex": "",
        }));
    };
    let size = usize::try_from(size)
        .map_err(|_| format!("PDB: MSF 2.00 stream {index} size does not fit in memory"))?;
    let prefix_len = size.min(MSF2_STREAM_PREFIX_BYTES);
    let suffix_len = size.min(MSF2_STREAM_SUFFIX_BYTES);
    let mut prefix = Vec::with_capacity(prefix_len);
    let mut prefix_nonzero = 0u64;
    for offset in 0..prefix_len {
        let byte = msf2_stream_byte(bytes, page_size, num_pages, stream, index, offset)?;
        if byte != 0 {
            prefix_nonzero = prefix_nonzero.saturating_add(1);
        }
        prefix.push(byte);
    }
    let suffix_start = size.saturating_sub(suffix_len);
    let mut suffix = Vec::with_capacity(suffix_len);
    for offset in suffix_start..size {
        suffix.push(msf2_stream_byte(
            bytes, page_size, num_pages, stream, index, offset,
        )?);
    }
    Ok(json!({
        "sampled_prefix_bytes": prefix_len as u64,
        "prefix_hex": hex_lower(&prefix),
        "prefix_nonzero_bytes": prefix_nonzero,
        "sampled_suffix_bytes": suffix_len as u64,
        "suffix_hex": hex_lower(&suffix),
    }))
}

fn parse_msf2_stream_digest(
    bytes: &[u8],
    page_size: u32,
    num_pages: u16,
    stream: &Msf2Stream,
    index: usize,
    budget_remaining: &mut u64,
) -> Result<(Option<String>, bool), String> {
    let Some(size) = stream.size else {
        return Ok((None, false));
    };
    let size_u64 = u64::from(size);
    if size_u64 > *budget_remaining {
        return Ok((None, true));
    }
    let mut remaining = size as usize;
    let mut hasher = Sha256::new();
    for &page in &stream.pages {
        if remaining == 0 {
            break;
        }
        let slice = msf2_page_slice(bytes, page_size, page, num_pages)?;
        let take = remaining.min(slice.len());
        hasher.update(&slice[..take]);
        remaining -= take;
    }
    if remaining != 0 {
        return Err(format!("PDB: MSF 2.00 stream {index} is truncated"));
    }
    *budget_remaining = budget_remaining.saturating_sub(size_u64);
    let digest = hasher.finalize();
    Ok((Some(hex_lower(&digest)), false))
}

fn parse_msf2(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 60 {
        return Err(format!(
            "PDB: truncated MSF 2.00 header (need 60 bytes, have {})",
            bytes.len()
        ));
    }
    if !bytes.starts_with(MSF2_MAGIC) {
        return Err("PDB: invalid MSF 2.00 magic signature".to_string());
    }
    let mut reader = Reader::new(bytes);
    reader.skip(MSF2_MAGIC.len(), "MSF 2.00 magic")?;
    let page_size = reader.read_u32("MSF 2.00 page size")?;
    let active_fpm = reader.read_u16("MSF 2.00 start page")?;
    let num_pages = reader.read_u16("MSF 2.00 page count")?;
    let directory_bytes = reader.read_u32("MSF 2.00 root stream size")?;
    let unknown = reader.read_u32("MSF 2.00 reserved field")?;

    if !is_valid_small_block_size(page_size) {
        return Err(format!("PDB: unsupported MSF 2.00 page size {page_size}"));
    }
    if num_pages == 0 {
        return Err("PDB: MSF 2.00 page count is zero".to_string());
    }
    if active_fpm == 0 || active_fpm >= num_pages {
        return Err(format!(
            "PDB: MSF 2.00 start page {active_fpm} is invalid for {num_pages} pages"
        ));
    }
    let page_size_usize = page_size as usize;
    if !bytes.len().is_multiple_of(page_size_usize) {
        return Err(format!(
            "PDB: MSF 2.00 file size {} is not a multiple of page size {page_size}",
            bytes.len()
        ));
    }
    let available_pages_u64 = (bytes.len() / page_size_usize) as u64;
    if u64::from(num_pages) > available_pages_u64 {
        return Err(format!(
            "PDB: truncated MSF 2.00 container (declared {num_pages} pages, file has {available_pages_u64})"
        ));
    }
    if directory_bytes < 4 {
        return Err(format!(
            "PDB: MSF 2.00 root stream size {directory_bytes} is too small"
        ));
    }
    let root_pages_u64 = ceil_div_u64(u64::from(directory_bytes), u64::from(page_size))
        .ok_or_else(|| "PDB: MSF 2.00 root page count overflow".to_string())?;
    let root_pages = usize::try_from(root_pages_u64)
        .map_err(|_| "PDB: MSF 2.00 root page count too large".to_string())?;
    let root_page_list_bytes = root_pages
        .checked_mul(2)
        .ok_or_else(|| "PDB: MSF 2.00 root page list size overflow".to_string())?;
    let header_end = 60usize
        .checked_add(root_page_list_bytes)
        .ok_or_else(|| "PDB: MSF 2.00 root page list offset overflow".to_string())?;
    if header_end > page_size_usize {
        return Err("PDB: MSF 2.00 root page list exceeds the header page".to_string());
    }
    let mut root_page_numbers = Vec::new();
    root_page_numbers
        .try_reserve_exact(root_pages)
        .map_err(|_| "PDB: unable to allocate MSF 2.00 root page list".to_string())?;
    for _ in 0..root_pages {
        let page = reader.read_u16("MSF 2.00 root page number")?;
        if page == 0 || page >= num_pages {
            return Err(format!(
                "PDB: MSF 2.00 root page {page} is out of range ({num_pages} pages)"
            ));
        }
        root_page_numbers.push(page);
    }

    let directory_len = directory_bytes as usize;
    let mut directory = Vec::new();
    directory
        .try_reserve_exact(directory_len)
        .map_err(|_| "PDB: unable to allocate MSF 2.00 root stream".to_string())?;
    let mut remaining = directory_len;
    for &page in &root_page_numbers {
        if remaining == 0 {
            break;
        }
        let slice = msf2_page_slice(bytes, page_size, page, num_pages)?;
        let take = remaining.min(slice.len());
        directory.extend_from_slice(&slice[..take]);
        remaining -= take;
    }
    if remaining != 0 {
        return Err("PDB: MSF 2.00 root stream is truncated".to_string());
    }
    let directory_sha256 = sha256_hex(&directory);

    let mut directory_reader = Reader::new(&directory);
    let stream_count = directory_reader.read_u16("MSF 2.00 stream count")? as usize;
    let _reserved = directory_reader.read_u16("MSF 2.00 stream directory padding")?;
    if stream_count == 0 {
        return Err("PDB: MSF 2.00 root directory contains no streams".to_string());
    }
    if stream_count > MAX_STREAMS {
        return Err(format!(
            "PDB: MSF 2.00 stream count {stream_count} exceeds the {MAX_STREAMS} stream limit"
        ));
    }
    let mut sizes = Vec::new();
    sizes
        .try_reserve_exact(stream_count)
        .map_err(|_| "PDB: unable to allocate MSF 2.00 stream sizes".to_string())?;
    for _ in 0..stream_count {
        let size = directory_reader.read_u32("MSF 2.00 stream size")?;
        let _ignored = directory_reader.read_u32("MSF 2.00 stream reserved field")?;
        sizes.push(if size == NIL_STREAM_SIZE {
            None
        } else {
            Some(size)
        });
    }
    let mut page_counts = Vec::new();
    page_counts
        .try_reserve_exact(stream_count)
        .map_err(|_| "PDB: unable to allocate MSF 2.00 page counts".to_string())?;
    let mut total_pages = 0u64;
    for size in &sizes {
        let count = match size {
            Some(size) => ceil_div_u64(u64::from(*size), u64::from(page_size))
                .ok_or_else(|| "PDB: MSF 2.00 stream page count overflow".to_string())?,
            None => 0,
        };
        if count > u64::from(num_pages) {
            return Err(format!(
                "PDB: MSF 2.00 stream exceeds page count {num_pages}"
            ));
        }
        total_pages = total_pages
            .checked_add(count)
            .ok_or_else(|| "PDB: MSF 2.00 total stream page count overflow".to_string())?;
        page_counts.push(count);
    }
    let required_page_bytes = total_pages
        .checked_mul(2)
        .ok_or_else(|| "PDB: MSF 2.00 stream page list overflow".to_string())?;
    if required_page_bytes > directory_reader.remaining() as u64 {
        return Err(format!(
            "PDB: MSF 2.00 stream page lists truncated (need {required_page_bytes} bytes, {} available)",
            directory_reader.remaining()
        ));
    }
    let mut streams = Vec::new();
    streams
        .try_reserve_exact(stream_count)
        .map_err(|_| "PDB: unable to allocate MSF 2.00 streams".to_string())?;
    for (index, size) in sizes.iter().enumerate() {
        let count = page_counts[index] as usize;
        let mut pages = Vec::new();
        pages
            .try_reserve_exact(count)
            .map_err(|_| format!("PDB: unable to allocate pages for MSF 2.00 stream {index}"))?;
        for _ in 0..count {
            let page = directory_reader.read_u16("MSF 2.00 stream page number")?;
            if page >= num_pages {
                return Err(format!(
                    "PDB: MSF 2.00 stream {index} references page {page} out of range ({num_pages} pages)"
                ));
            }
            pages.push(page);
        }
        streams.push(Msf2Stream { size: *size, pages });
    }
    let directory_trailing_bytes = directory_reader.remaining();

    let mut budget = stream_digest_budget(bytes.len());
    let mut stream_rows = Vec::new();
    let streams_truncated = streams.len() > MAX_STREAMS_OUTPUT;
    let mut digests_truncated = false;
    for (index, stream) in streams.iter().enumerate() {
        if index >= MAX_STREAMS_OUTPUT {
            break;
        }
        let (digest, digest_truncated) =
            parse_msf2_stream_digest(bytes, page_size, num_pages, stream, index, &mut budget)?;
        digests_truncated |= digest_truncated;
        let size_value = stream.size.map(Value::from).unwrap_or(Value::Null);
        let name = if index == 0 {
            Some("old_msf_directory")
        } else {
            None
        };
        let payload_summary =
            msf2_stream_payload_summary(bytes, page_size, num_pages, stream, index)?;
        stream_rows.push(json!({
            "index": index as u64,
            "name": name,
            "size": size_value,
            "block_count": stream.pages.len() as u64,
            "sha256": digest,
            "digest_truncated": digest_truncated,
            "payload_summary": payload_summary,
        }));
    }
    let directory_blocks_truncated = root_page_numbers.len() > MAX_DIRECTORY_BLOCKS_OUTPUT;
    let directory_blocks: Vec<Value> = root_page_numbers
        .iter()
        .take(MAX_DIRECTORY_BLOCKS_OUTPUT)
        .map(|&page| Value::from(page))
        .collect();
    let truncated = directory_blocks_truncated || streams_truncated || digests_truncated;

    Ok(json!({
        "format": "pdb",
        "container": {
            "msf_version": "2.00",
            "magic": "Microsoft C/C++ program database 2.00",
            "block_size": page_size,
            "active_fpm": active_fpm,
            "block_count": num_pages,
            "available_blocks": available_pages_u64,
            "block_count_matches_file": available_pages_u64 == u64::from(num_pages),
            "directory_bytes": directory_bytes,
            "unknown": unknown,
            "directory_block_count": root_page_numbers.len() as u64,
            "directory_blocks": directory_blocks,
            "directory_blocks_truncated": directory_blocks_truncated,
            "directory_sha256": directory_sha256,
            "directory_trailing_bytes": directory_trailing_bytes as u64,
            "stream_count": streams.len() as u64,
            "streams": stream_rows,
            "streams_truncated": streams_truncated,
            "stream_digests_truncated": digests_truncated,
            "file_size": bytes.len() as u64,
        },
        "pdb_info": null,
        "dbi": null,
        "tpi": null,
        "ipi": null,
        "names": null,
        "link_info": null,
        "truncated": truncated,
        "scope": {
            "codeview_type_records_decoded": false,
            "module_symbol_records_decoded": false,
            "msf2_stream_contents_decoded": false,
            "msf2_stream_summaries_decoded": true,
            "msf2_payload_note": "legacy PDB 2.0 stream payloads are bounded to prefix/suffix summaries and digests",
        },
    }))
}

/// Parse a Microsoft PDB (MSF 7.00 or MSF 2.00) file into deterministic JSON.
pub fn parse_pdb(bytes: &[u8]) -> Result<Value, String> {
    if bytes.starts_with(MSF7_MAGIC) {
        parse_msf7(bytes)
    } else if bytes.starts_with(MSF2_MAGIC) {
        parse_msf2(bytes)
    } else {
        Err("PDB: unrecognized MSF signature (expected MSF 7.00 or 2.00)".to_string())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/pdb.rs"]
mod tests;
