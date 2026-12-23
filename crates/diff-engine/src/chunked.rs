use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::{AutoDiffEngine, Diff, DiffEngine, EditOp, push_delete, push_equal, push_insert};

/// Parameters for content-defined chunking used by the large-diff small-file
/// accelerator.
pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub(crate) const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const MAX_CANDIDATES_PER_CHUNK: usize = 8;
const MAX_CHUNK_DEPTH: usize = 2;

#[derive(Debug, Clone, Copy)]
struct ChunkParams {
    min_bytes: usize,
    max_bytes: usize,
    mask: u16,
}

/// Each recursive level subdivides unmatched gaps into smaller files, so
/// sparse edits close together still expose unchanged anchors between them.
fn chunk_params(depth: usize) -> ChunkParams {
    match depth {
        0 => ChunkParams {
            min_bytes: 64,
            max_bytes: 512,
            mask: 0xff,
        },
        1 => ChunkParams {
            min_bytes: 32,
            max_bytes: 256,
            mask: 0x7f,
        },
        _ => ChunkParams {
            min_bytes: 16,
            max_bytes: 64,
            mask: 0x1f,
        },
    }
}

const fn make_gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut index = 0usize;
    while index < table.len() {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = state;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        table[index] = value ^ (value >> 31);
        index += 1;
    }
    table
}

const GEAR_TABLE: [u64; 256] = make_gear_table();

/// Only the low boundary bits matter, so scanning uses a compact 16-bit table.
pub(crate) const GEAR_LOW: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut index = 0usize;
    while index < table.len() {
        table[index] = (GEAR_TABLE[index] & 0x1ff) as u16;
        index += 1;
    }
    table
};

#[derive(Default)]
pub(crate) struct U64Hasher(u64);

impl Hasher for U64Hasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut hash = FNV_OFFSET;
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
        self.0 = hash;
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

pub(crate) type ChunkMap = HashMap<u64, Vec<usize>, BuildHasherDefault<U64Hasher>>;

#[inline]
fn hash_chunk(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET ^ (bytes.len() as u64);
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        hash = (hash ^ word).wrapping_mul(FNV_PRIME);
    }
    for &byte in remainder {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
    }
    hash
}

#[derive(Debug, Clone, Copy)]
struct Chunk {
    start: usize,
    end: usize,
    hash: u64,
}

impl Chunk {
    #[inline]
    fn len(&self) -> usize {
        self.end - self.start
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ChunkStats {
    pub chunks: usize,
    pub anchors: usize,
    pub small_files: usize,
}

/// Split bytes into small content-defined chunks.
///
/// The boundary hash keeps a short rolling window (the gear hash shifts older
/// bytes out), so insertions/deletions only disturb boundaries near the edit
/// and equal regions resynchronise quickly.
fn split_chunks(bytes: &[u8], params: ChunkParams) -> Vec<Chunk> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::with_capacity(bytes.len() / (params.min_bytes * 2) + 2);
    let mut start = 0usize;
    let mut gear = 0u16;
    for (index, &byte) in bytes.iter().enumerate() {
        gear = (gear << 1).wrapping_add(GEAR_LOW[byte as usize]);
        let end = index + 1;
        let len = end - start;
        if len >= params.min_bytes && ((gear & params.mask) == 0 || len >= params.max_bytes) {
            chunks.push(Chunk {
                start,
                end,
                hash: hash_chunk(&bytes[start..end]),
            });
            start = end;
        }
    }
    if start < bytes.len() {
        chunks.push(Chunk {
            start,
            end: bytes.len(),
            hash: hash_chunk(&bytes[start..]),
        });
    }
    chunks
}

fn append_shifted(ops: &mut Vec<EditOp>, diff: &Diff, old_base: usize, new_base: usize) {
    for op in &diff.ops {
        match *op {
            EditOp::Equal {
                old_start,
                new_start,
                len,
            } => push_equal(
                ops,
                old_base.saturating_add(old_start),
                new_base.saturating_add(new_start),
                len,
            ),
            EditOp::Delete { old_start, len } => {
                push_delete(ops, old_base.saturating_add(old_start), len);
            }
            EditOp::Insert { new_start, len } => {
                push_insert(ops, new_base.saturating_add(new_start), len);
            }
        }
    }
}

fn replace_gap(
    ops: &mut Vec<EditOp>,
    old: &[u8],
    new: &[u8],
    old_base: usize,
    new_base: usize,
    truncated: &mut bool,
) {
    if !old.is_empty() {
        push_delete(ops, old_base, old.len());
    }
    if !new.is_empty() {
        push_insert(ops, new_base, new.len());
    }
    if !old.is_empty() && !new.is_empty() {
        *truncated = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_gap(
    old: &[u8],
    new: &[u8],
    old_base: usize,
    new_base: usize,
    exact: &DiffEngine,
    config: &AutoDiffEngine,
    depth: usize,
    ops: &mut Vec<EditOp>,
    truncated: &mut bool,
    stats: &mut ChunkStats,
) {
    if old.is_empty() || new.is_empty() {
        if !old.is_empty() {
            push_delete(ops, old_base, old.len());
        }
        if !new.is_empty() {
            push_insert(ops, new_base, new.len());
        }
        return;
    }
    let total = old.len().saturating_add(new.len());
    if total <= config.small_file_limit || depth >= MAX_CHUNK_DEPTH {
        if total <= config.small_file_limit {
            let local = exact.diff_bytes(old, new);
            append_shifted(ops, &local, old_base, new_base);
            if local.truncated {
                *truncated = true;
            }
            stats.small_files += 1;
            return;
        }
        replace_gap(ops, old, new, old_base, new_base, truncated);
        return;
    }
    chunked_diff(
        old,
        new,
        old_base,
        new_base,
        exact,
        config,
        depth + 1,
        ops,
        truncated,
        stats,
    );
}

#[allow(clippy::too_many_arguments)]
fn chunked_diff(
    old: &[u8],
    new: &[u8],
    old_base: usize,
    new_base: usize,
    exact: &DiffEngine,
    config: &AutoDiffEngine,
    depth: usize,
    ops: &mut Vec<EditOp>,
    truncated: &mut bool,
    stats: &mut ChunkStats,
) {
    let params = chunk_params(depth);
    let old_chunks = split_chunks(old, params);
    let new_chunks = split_chunks(new, params);
    stats.chunks += old_chunks.len().saturating_add(new_chunks.len());

    let mut old_map: ChunkMap =
        ChunkMap::with_capacity_and_hasher(old_chunks.len(), BuildHasherDefault::default());
    for (index, chunk) in old_chunks.iter().enumerate() {
        old_map.entry(chunk.hash).or_default().push(index);
    }

    // Match chunks monotonically by their content hash and verify the bytes so
    // hash collisions can never corrupt the resulting edit script.
    let mut anchors: Vec<(usize, usize)> = Vec::new();
    let mut old_cursor = 0usize;
    for (new_index, new_chunk) in new_chunks.iter().enumerate() {
        let Some(candidates) = old_map.get(&new_chunk.hash) else {
            continue;
        };
        let start = candidates.partition_point(|&index| index < old_cursor);
        let new_slice = &new[new_chunk.start..new_chunk.end];
        for &old_index in candidates[start..].iter().take(MAX_CANDIDATES_PER_CHUNK) {
            let old_chunk = old_chunks[old_index];
            if old_chunk.len() == new_chunk.len()
                && old[old_chunk.start..old_chunk.end] == *new_slice
            {
                anchors.push((old_index, new_index));
                old_cursor = old_index + 1;
                break;
            }
        }
    }
    stats.anchors += anchors.len();

    if anchors.is_empty() {
        replace_gap(ops, old, new, old_base, new_base, truncated);
        return;
    }

    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    for (old_index, new_index) in anchors {
        let old_chunk = old_chunks[old_index];
        let new_chunk = new_chunks[new_index];
        let gap_old = &old[old_pos..old_chunk.start];
        let gap_new = &new[new_pos..new_chunk.start];
        diff_gap(
            gap_old,
            gap_new,
            old_base.saturating_add(old_pos),
            new_base.saturating_add(new_pos),
            exact,
            config,
            depth,
            ops,
            truncated,
            stats,
        );
        push_equal(
            ops,
            old_base.saturating_add(old_chunk.start),
            new_base.saturating_add(new_chunk.start),
            old_chunk.len(),
        );
        old_pos = old_chunk.end;
        new_pos = new_chunk.end;
    }
    diff_gap(
        &old[old_pos..],
        &new[new_pos..],
        old_base.saturating_add(old_pos),
        new_base.saturating_add(new_pos),
        exact,
        config,
        depth,
        ops,
        truncated,
        stats,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn diff_chunked(
    old: &[u8],
    new: &[u8],
    old_base: usize,
    new_base: usize,
    config: &AutoDiffEngine,
    ops: &mut Vec<EditOp>,
    truncated: &mut bool,
) -> ChunkStats {
    let exact = DiffEngine::with_max_edit_distance(config.max_edit_distance);
    let mut stats = ChunkStats::default();
    chunked_diff(
        old, new, old_base, new_base, &exact, config, 0, ops, truncated, &mut stats,
    );
    stats
}
