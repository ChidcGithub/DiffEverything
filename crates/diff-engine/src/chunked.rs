use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::{AutoDiffEngine, DiffEngine, EditOp, push_delete, push_equal, push_insert};

/// Parameters for content-defined chunking used by the large-diff small-file
/// accelerator.
pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
pub(crate) const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const MAX_CANDIDATES_PER_CHUNK: usize = 8;
const MAX_CHUNK_DEPTH: usize = 2;
const ANCHOR_LOOKAHEAD_CHUNKS: usize = 8;
const MIN_ANCHOR_RUN_CHUNKS: usize = 2;
const SPLIT_BLOCK_BYTES: usize = 64 * 1024;
const SPLIT_LANES: usize = 8;
const SPLIT_LANE_THRESHOLD: usize = 512;

#[derive(Debug, Clone, Copy)]
struct ChunkParams {
    min_bytes: usize,
    max_bytes: usize,
    mask: u8,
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

/// Only the low byte of the gear state participates in boundary masks.
const GEAR_BYTE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut index = 0usize;
    while index < table.len() {
        table[index] = GEAR_TABLE[index] as u8;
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

pub(crate) enum ChunkLocations {
    One(usize),
    Two(usize, usize),
    Many(Vec<usize>),
}

impl ChunkLocations {
    #[inline]
    pub(crate) fn push(&mut self, index: usize) {
        match self {
            Self::One(first) => {
                let first = *first;
                *self = Self::Two(first, index);
            }
            Self::Two(first, second) => {
                let (first, second) = (*first, *second);
                *self = Self::Many(vec![first, second, index]);
            }
            Self::Many(indices) => indices.push(index),
        }
    }
}

pub(crate) type ChunkMap = HashMap<u64, ChunkLocations, BuildHasherDefault<U64Hasher>>;

#[inline]
fn hash_chunk(bytes: &[u8]) -> u64 {
    let len = bytes.len() as u64;
    let mut h0 = FNV_OFFSET ^ len;
    let mut h1 = FNV_OFFSET.rotate_left(17) ^ len;
    let mut h2 = FNV_OFFSET.rotate_left(34) ^ len;
    let mut h3 = FNV_OFFSET.rotate_left(51) ^ len;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    let mut index = 0usize;
    while index + 4 <= chunks.len() {
        h0 = (h0 ^ u64::from_le_bytes(chunks[index])).wrapping_mul(FNV_PRIME);
        h1 = (h1 ^ u64::from_le_bytes(chunks[index + 1])).wrapping_mul(FNV_PRIME);
        h2 = (h2 ^ u64::from_le_bytes(chunks[index + 2])).wrapping_mul(FNV_PRIME);
        h3 = (h3 ^ u64::from_le_bytes(chunks[index + 3])).wrapping_mul(FNV_PRIME);
        index += 4;
    }
    let mut hash = h0 ^ h1.rotate_left(17) ^ h2.rotate_left(34) ^ h3.rotate_left(51);
    while index < chunks.len() {
        let word = u64::from_le_bytes(chunks[index]);
        hash = (hash ^ word).wrapping_mul(FNV_PRIME);
        index += 1;
    }
    for &byte in remainder {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
    }
    hash
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) hash: u64,
}

impl Chunk {
    #[inline]
    pub(crate) fn len(&self) -> usize {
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
#[inline(always)]
fn gear_step(gear: u8, byte: u8) -> u8 {
    (gear << 1).wrapping_add(GEAR_BYTE[byte as usize])
}

#[inline]
fn gear_before(bytes: &[u8], position: usize) -> u8 {
    debug_assert!(position >= 8);
    let mut gear = 0u8;
    for &byte in &bytes[position - 8..position] {
        gear = gear_step(gear, byte);
    }
    gear
}

struct ChunkBuilder<'a> {
    bytes: &'a [u8],
    params: ChunkParams,
    chunks: Vec<Chunk>,
    start: usize,
}

impl<'a> ChunkBuilder<'a> {
    fn new(bytes: &'a [u8], params: ChunkParams) -> Self {
        let capacity = bytes.len() / (params.min_bytes * 2) + 2;
        Self {
            bytes,
            params,
            chunks: Vec::with_capacity(capacity),
            start: 0,
        }
    }

    #[inline]
    fn emit(&mut self, end: usize) {
        let start = self.start;
        self.chunks.push(Chunk {
            start,
            end,
            hash: hash_chunk(&self.bytes[start..end]),
        });
        self.start = end;
    }

    #[inline]
    fn candidate(&mut self, position: usize) {
        let len = self.bytes.len();
        let min_bytes = self.params.min_bytes;
        let max_bytes = self.params.max_bytes;
        loop {
            if self.start >= len {
                return;
            }
            let min_end = self.start + min_bytes;
            if min_end > len {
                return;
            }
            let max_end = (self.start + max_bytes).min(len);
            if position > max_end {
                self.emit(max_end);
                continue;
            }
            if position < min_end {
                return;
            }
            self.emit(position);
            return;
        }
    }

    fn finish(mut self) -> Vec<Chunk> {
        let len = self.bytes.len();
        let min_bytes = self.params.min_bytes;
        let max_bytes = self.params.max_bytes;
        while self.start < len {
            let min_end = self.start + min_bytes;
            if min_end > len {
                self.emit(len);
                break;
            }
            let max_end = (self.start + max_bytes).min(len);
            self.emit(max_end);
        }
        self.chunks
    }
}

fn split_chunks_whole(bytes: &[u8], params: ChunkParams) -> Vec<Chunk> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let len = bytes.len();
    let mask = params.mask;
    let candidates: Vec<usize> = if len >= 512 {
        // The low byte of the gear state only depends on the last eight
        // bytes, so eight contiguous lanes with an 8-byte warm-up produce the
        // exact same candidate stream while giving the CPU independent chains.
        const LANES: usize = 8;
        let seg_len = len / LANES;
        let l0 = &bytes[0..seg_len];
        let l1 = &bytes[seg_len..2 * seg_len];
        let l2 = &bytes[2 * seg_len..3 * seg_len];
        let l3 = &bytes[3 * seg_len..4 * seg_len];
        let l4 = &bytes[4 * seg_len..5 * seg_len];
        let l5 = &bytes[5 * seg_len..6 * seg_len];
        let l6 = &bytes[6 * seg_len..7 * seg_len];
        let l7 = &bytes[7 * seg_len..];
        let mut c0 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c1 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c2 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c3 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c4 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c5 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c6 = Vec::with_capacity(seg_len / 256 + 4);
        let mut c7 = Vec::with_capacity(seg_len / 256 + 4);
        let warm = |start: usize| -> u8 {
            let mut gear = 0u8;
            for &byte in &bytes[start - 8..start] {
                gear = gear_step(gear, byte);
            }
            gear
        };
        let mut g0 = 0u8;
        let mut g1 = warm(seg_len);
        let mut g2 = warm(2 * seg_len);
        let mut g3 = warm(3 * seg_len);
        let mut g4 = warm(4 * seg_len);
        let mut g5 = warm(5 * seg_len);
        let mut g6 = warm(6 * seg_len);
        let mut g7 = warm(7 * seg_len);
        for i in 0..seg_len {
            g0 = gear_step(g0, l0[i]);
            g1 = gear_step(g1, l1[i]);
            g2 = gear_step(g2, l2[i]);
            g3 = gear_step(g3, l3[i]);
            g4 = gear_step(g4, l4[i]);
            g5 = gear_step(g5, l5[i]);
            g6 = gear_step(g6, l6[i]);
            g7 = gear_step(g7, l7[i]);
            let h0 = (g0 & mask) == 0;
            let h1 = (g1 & mask) == 0;
            let h2 = (g2 & mask) == 0;
            let h3 = (g3 & mask) == 0;
            let h4 = (g4 & mask) == 0;
            let h5 = (g5 & mask) == 0;
            let h6 = (g6 & mask) == 0;
            let h7 = (g7 & mask) == 0;
            if h0 | h1 | h2 | h3 | h4 | h5 | h6 | h7 {
                if h0 {
                    c0.push(i + 1);
                }
                if h1 {
                    c1.push(seg_len + i + 1);
                }
                if h2 {
                    c2.push(2 * seg_len + i + 1);
                }
                if h3 {
                    c3.push(3 * seg_len + i + 1);
                }
                if h4 {
                    c4.push(4 * seg_len + i + 1);
                }
                if h5 {
                    c5.push(5 * seg_len + i + 1);
                }
                if h6 {
                    c6.push(6 * seg_len + i + 1);
                }
                if h7 {
                    c7.push(7 * seg_len + i + 1);
                }
            }
        }
        for (i, &byte) in l7.iter().enumerate().skip(seg_len) {
            g7 = gear_step(g7, byte);
            if (g7 & mask) == 0 {
                c7.push(7 * seg_len + i + 1);
            }
        }
        let mut all = Vec::with_capacity(len / 256 + 4);
        all.append(&mut c0);
        all.append(&mut c1);
        all.append(&mut c2);
        all.append(&mut c3);
        all.append(&mut c4);
        all.append(&mut c5);
        all.append(&mut c6);
        all.append(&mut c7);
        all
    } else {
        let mut all = Vec::with_capacity(len / 256 + 4);
        let mut gear = 0u8;
        for (index, &byte) in bytes.iter().enumerate() {
            gear = gear_step(gear, byte);
            if (gear & mask) == 0 {
                all.push(index + 1);
            }
        }
        all
    };

    let mut chunks = Vec::with_capacity(bytes.len() / (params.min_bytes * 2) + 2);
    let mut start = 0usize;
    let mut candidate_index = 0usize;
    while start < len {
        let min_end = start + params.min_bytes;
        if min_end > len {
            chunks.push(Chunk {
                start,
                end: len,
                hash: hash_chunk(&bytes[start..len]),
            });
            break;
        }
        while candidate_index < candidates.len() && candidates[candidate_index] < min_end {
            candidate_index += 1;
        }
        let max_end = (start + params.max_bytes).min(len);
        let end = if candidate_index < candidates.len() && candidates[candidate_index] <= max_end {
            let end = candidates[candidate_index];
            candidate_index += 1;
            end
        } else {
            max_end
        };
        chunks.push(Chunk {
            start,
            end,
            hash: hash_chunk(&bytes[start..end]),
        });
        start = end;
    }
    chunks
}

fn split_chunks(bytes: &[u8], params: ChunkParams) -> Vec<Chunk> {
    if bytes.is_empty() {
        return Vec::new();
    }
    // Small and medium inputs use the whole-input lane pass directly; its
    // candidate buffer is tiny relative to the input. Large inputs switch to
    // bounded 64 KiB blocks so candidate memory stays constant regardless of
    // input size and recursion depth.
    if bytes.len() <= 1024 * 1024 {
        return split_chunks_whole(bytes, params);
    }
    let mut builder = ChunkBuilder::new(bytes, params);
    let mask = params.mask;
    let spacing = usize::from(mask) + 1;

    // Scan in bounded blocks so candidate offsets never occupy memory for the
    // whole input. Within each block eight independent gear chains preserve
    // the exact sequential candidate stream while exposing instruction-level
    // parallelism; candidates are fed to the monotone chunk builder in order.
    let mut block_start = 0usize;
    let mut lane_candidates: [Vec<usize>; SPLIT_LANES] = std::array::from_fn(|_| Vec::new());
    for block in bytes.chunks(SPLIT_BLOCK_BYTES) {
        let block_len = block.len();
        if block_len < SPLIT_LANE_THRESHOLD {
            let mut gear = if block_start == 0 {
                0
            } else {
                gear_before(bytes, block_start)
            };
            for (index, &byte) in block.iter().enumerate() {
                gear = gear_step(gear, byte);
                if (gear & mask) == 0 {
                    builder.candidate(block_start + index + 1);
                }
            }
        } else {
            let seg_len = block_len / SPLIT_LANES;
            let l0 = &block[0..seg_len];
            let l1 = &block[seg_len..2 * seg_len];
            let l2 = &block[2 * seg_len..3 * seg_len];
            let l3 = &block[3 * seg_len..4 * seg_len];
            let l4 = &block[4 * seg_len..5 * seg_len];
            let l5 = &block[5 * seg_len..6 * seg_len];
            let l6 = &block[6 * seg_len..7 * seg_len];
            let l7 = &block[7 * seg_len..];
            let lane_capacity = seg_len / spacing + 8;
            for lane in &mut lane_candidates {
                lane.clear();
                if lane.capacity() < lane_capacity {
                    lane.reserve(lane_capacity - lane.capacity());
                }
            }
            let [c0, c1, c2, c3, c4, c5, c6, c7] = &mut lane_candidates;
            let mut g0 = if block_start == 0 {
                0
            } else {
                gear_before(bytes, block_start)
            };
            let mut g1 = gear_before(bytes, block_start + seg_len);
            let mut g2 = gear_before(bytes, block_start + 2 * seg_len);
            let mut g3 = gear_before(bytes, block_start + 3 * seg_len);
            let mut g4 = gear_before(bytes, block_start + 4 * seg_len);
            let mut g5 = gear_before(bytes, block_start + 5 * seg_len);
            let mut g6 = gear_before(bytes, block_start + 6 * seg_len);
            let mut g7 = gear_before(bytes, block_start + 7 * seg_len);
            for i in 0..seg_len {
                g0 = gear_step(g0, l0[i]);
                g1 = gear_step(g1, l1[i]);
                g2 = gear_step(g2, l2[i]);
                g3 = gear_step(g3, l3[i]);
                g4 = gear_step(g4, l4[i]);
                g5 = gear_step(g5, l5[i]);
                g6 = gear_step(g6, l6[i]);
                g7 = gear_step(g7, l7[i]);
                let h0 = (g0 & mask) == 0;
                let h1 = (g1 & mask) == 0;
                let h2 = (g2 & mask) == 0;
                let h3 = (g3 & mask) == 0;
                let h4 = (g4 & mask) == 0;
                let h5 = (g5 & mask) == 0;
                let h6 = (g6 & mask) == 0;
                let h7 = (g7 & mask) == 0;
                if h0 | h1 | h2 | h3 | h4 | h5 | h6 | h7 {
                    if h0 {
                        c0.push(block_start + i + 1);
                    }
                    if h1 {
                        c1.push(block_start + seg_len + i + 1);
                    }
                    if h2 {
                        c2.push(block_start + 2 * seg_len + i + 1);
                    }
                    if h3 {
                        c3.push(block_start + 3 * seg_len + i + 1);
                    }
                    if h4 {
                        c4.push(block_start + 4 * seg_len + i + 1);
                    }
                    if h5 {
                        c5.push(block_start + 5 * seg_len + i + 1);
                    }
                    if h6 {
                        c6.push(block_start + 6 * seg_len + i + 1);
                    }
                    if h7 {
                        c7.push(block_start + 7 * seg_len + i + 1);
                    }
                }
            }
            for (index, &byte) in l7.iter().enumerate().skip(seg_len) {
                g7 = gear_step(g7, byte);
                if (g7 & mask) == 0 {
                    c7.push(block_start + 7 * seg_len + index + 1);
                }
            }
            for lane in [&*c0, &*c1, &*c2, &*c3, &*c4, &*c5, &*c6, &*c7] {
                for &position in lane {
                    builder.candidate(position);
                }
            }
        }
        block_start += block_len;
    }
    builder.finish()
}

#[inline]
fn sample_hash(mut value: u64) -> u64 {
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    value
}

/// Cheap overlap probe used only before descending into finer chunk levels
/// when the current level found no anchors. Chunk boundaries are content
/// defined, so shared regions generally leave matching fixed-width prefixes at
/// chunk starts even when the chunks themselves contain edited bytes. This
/// avoids rescanning unrelated inputs at every depth.
fn likely_shared_bytes(old_chunks: &[Chunk], new_chunks: &[Chunk], old: &[u8], new: &[u8]) -> bool {
    const SAMPLE_BYTES: usize = 8;
    if old.len() < 16 || new.len() < 16 {
        return true;
    }
    let collect = |chunks: &[Chunk], bytes: &[u8]| -> Vec<u64> {
        let mut samples = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            if chunk.len() >= SAMPLE_BYTES && chunk.start + SAMPLE_BYTES <= bytes.len() {
                let word = u64::from_le_bytes([
                    bytes[chunk.start],
                    bytes[chunk.start + 1],
                    bytes[chunk.start + 2],
                    bytes[chunk.start + 3],
                    bytes[chunk.start + 4],
                    bytes[chunk.start + 5],
                    bytes[chunk.start + 6],
                    bytes[chunk.start + 7],
                ]);
                samples.push(sample_hash(word));
            }
        }
        samples
    };
    let mut old_samples = collect(old_chunks, old);
    if old_samples.is_empty() {
        return true;
    }
    old_samples.sort_unstable();
    for chunk in new_chunks {
        if chunk.len() < SAMPLE_BYTES || chunk.start + SAMPLE_BYTES > new.len() {
            continue;
        }
        let word = u64::from_le_bytes([
            new[chunk.start],
            new[chunk.start + 1],
            new[chunk.start + 2],
            new[chunk.start + 3],
            new[chunk.start + 4],
            new[chunk.start + 5],
            new[chunk.start + 6],
            new[chunk.start + 7],
        ]);
        if old_samples.binary_search(&sample_hash(word)).is_ok() {
            return true;
        }
    }
    false
}

#[inline]
fn chunk_run_len(
    old_chunks: &[Chunk],
    new_chunks: &[Chunk],
    old_index: usize,
    new_index: usize,
) -> usize {
    let limit = ANCHOR_LOOKAHEAD_CHUNKS
        .min(old_chunks.len() - old_index)
        .min(new_chunks.len() - new_index);
    let mut run = 0usize;
    while run < limit {
        let old_chunk = old_chunks[old_index + run];
        let new_chunk = new_chunks[new_index + run];
        if old_chunk.hash != new_chunk.hash || old_chunk.len() != new_chunk.len() {
            break;
        }
        run += 1;
    }
    run
}

/// Match chunk runs monotonically between both sides.
///
/// Repeated chunk contents can occur many times in one side. Choosing the
/// earliest occurrence blindly can jump to a distant partial chunk and discard
/// most of a valid alignment, so a bounded candidate set near both the local
/// diagonal and the proportional position is scored by consecutive
/// hash/length agreement. Exact-diagonal candidates are preferred, isolated
/// short runs far from the current alignment are rejected, and an ambiguous
/// diagonal change is only accepted after a grace window so small edits stay
/// inside exact gap diffs. Full chunk content is verified before every anchor
/// is emitted; candidate and lookahead work is bounded linearly per chunk.
pub(crate) fn match_chunks<T: Eq>(
    old: &[T],
    new: &[T],
    old_chunks: &[Chunk],
    new_chunks: &[Chunk],
    alignment_grace: usize,
) -> Vec<(usize, usize)> {
    let mut old_map: ChunkMap =
        ChunkMap::with_capacity_and_hasher(old_chunks.len(), BuildHasherDefault::default());
    for (index, chunk) in old_chunks.iter().enumerate() {
        old_map
            .entry(chunk.hash)
            .and_modify(|locations| locations.push(index))
            .or_insert(ChunkLocations::One(index));
    }

    let mut anchors = Vec::new();
    let mut old_cursor = 0usize;
    let mut new_index = 0usize;
    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    let mut have_anchor = false;
    let old_total = old.len();
    let new_total = new.len().max(1);
    let proportional = |start: usize| -> usize {
        if old_total == new_total {
            return start;
        }
        if let Some(product) = start.checked_mul(old_total) {
            return product / new_total;
        }
        ((start as u128 * old_total as u128) / new_total as u128) as usize
    };
    while new_index < new_chunks.len() {
        let new_chunk = new_chunks[new_index];
        let Some(locations) = old_map.get(&new_chunk.hash) else {
            new_index += 1;
            continue;
        };
        let local = if have_anchor {
            old_pos.saturating_add(new_chunk.start.saturating_sub(new_pos))
        } else {
            proportional(new_chunk.start)
        };
        let mut candidates = [usize::MAX; MAX_CANDIDATES_PER_CHUNK];
        let mut count = 0usize;
        let mut push_candidate = |index: usize| {
            if index >= old_cursor
                && count < MAX_CANDIDATES_PER_CHUNK
                && !candidates[..count].contains(&index)
            {
                candidates[count] = index;
                count += 1;
            }
        };
        match locations {
            ChunkLocations::One(index) => push_candidate(*index),
            ChunkLocations::Two(first, second) => {
                push_candidate(*first);
                push_candidate(*second);
            }
            ChunkLocations::Many(indices) => {
                let start = indices.partition_point(|&index| index < old_cursor);
                if start >= indices.len() {
                    new_index += 1;
                    continue;
                }
                push_candidate(indices[start]);
                let proportional_target = if have_anchor {
                    proportional(new_chunk.start)
                } else {
                    local
                };
                for target in [local, proportional_target] {
                    let relative =
                        indices[start..].partition_point(|&index| old_chunks[index].start < target);
                    let position = start + relative;
                    if position < indices.len() {
                        push_candidate(indices[position]);
                    }
                    if position > start {
                        push_candidate(indices[position - 1]);
                    }
                }
            }
        }
        let mut best_exact: Option<(usize, usize)> = None;
        let mut best_alternate: Option<(usize, usize)> = None;
        for &old_index in &candidates[..count] {
            let old_chunk = old_chunks[old_index];
            if old_chunk.len() != new_chunk.len()
                || old[old_chunk.start..old_chunk.end] != new[new_chunk.start..new_chunk.end]
            {
                continue;
            }
            let distance = old_chunk.start.abs_diff(local);
            let run = chunk_run_len(old_chunks, new_chunks, old_index, new_index);
            if run < MIN_ANCHOR_RUN_CHUNKS && distance != 0 {
                continue;
            }
            if distance > alignment_grace && run < ANCHOR_LOOKAHEAD_CHUNKS {
                continue;
            }
            let slot = if distance == 0 {
                &mut best_exact
            } else {
                &mut best_alternate
            };
            if slot.is_none_or(|(best_old, best_run)| {
                run > best_run
                    || (run == best_run
                        && (distance < old_chunks[best_old].start.abs_diff(local)
                            || (distance == old_chunks[best_old].start.abs_diff(local)
                                && old_index < best_old)))
            }) {
                *slot = Some((old_index, run));
            }
        }
        let chosen = if best_exact.is_some() {
            best_exact
        } else if have_anchor && new_chunk.start.saturating_sub(new_pos) <= alignment_grace {
            None
        } else {
            best_alternate
        };
        let Some((old_index, run)) = chosen else {
            new_index += 1;
            continue;
        };
        let mut committed = 0usize;
        for offset in 0..run {
            let candidate_old = old_index + offset;
            let candidate_new = new_index + offset;
            let old_chunk = old_chunks[candidate_old];
            let new_chunk = new_chunks[candidate_new];
            if offset != 0
                && (old_chunk.len() != new_chunk.len()
                    || old[old_chunk.start..old_chunk.end] != new[new_chunk.start..new_chunk.end])
            {
                break;
            }
            anchors.push((candidate_old, candidate_new));
            old_cursor = candidate_old + 1;
            old_pos = old_chunk.end;
            new_pos = new_chunk.end;
            have_anchor = true;
            committed += 1;
        }
        new_index += committed.max(1);
    }
    anchors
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
            if exact.diff_bytes_into(old, new, ops, old_base, new_base) {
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
    let (old_chunks, new_chunks) = (split_chunks(old, params), split_chunks(new, params));
    stats.chunks += old_chunks.len().saturating_add(new_chunks.len());

    let anchors = match_chunks(old, new, &old_chunks, &new_chunks, params.max_bytes * 2);
    stats.anchors += anchors.len();

    if anchors.is_empty() {
        if depth < MAX_CHUNK_DEPTH && likely_shared_bytes(&old_chunks, &new_chunks, old, new) {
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
        } else {
            replace_gap(ops, old, new, old_base, new_base, truncated);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn split_chunks_reference(bytes: &[u8], params: ChunkParams) -> Vec<Chunk> {
        if bytes.is_empty() {
            return Vec::new();
        }
        let mut chunks = Vec::new();
        let mut start = 0usize;
        let mut gear = 0u8;
        for (index, &byte) in bytes.iter().enumerate() {
            gear = gear_step(gear, byte);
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

    #[test]
    fn lane_split_matches_sequential_reference() {
        let mut state = 0x243f_6a88_85a3_08d3u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..80 {
            let len = if case < 10 {
                case * 37
            } else {
                513 + (next() % 4096) as usize
            };
            let bytes: Vec<u8> = (0..len).map(|_| (next() >> 24) as u8).collect();
            for depth in 0..=2 {
                let params = chunk_params(depth);
                let fast: Vec<(usize, usize, u64)> = split_chunks(&bytes, params)
                    .into_iter()
                    .map(|chunk| (chunk.start, chunk.end, chunk.hash))
                    .collect();
                let reference: Vec<(usize, usize, u64)> = split_chunks_reference(&bytes, params)
                    .into_iter()
                    .map(|chunk| (chunk.start, chunk.end, chunk.hash))
                    .collect();
                assert_eq!(fast, reference, "case={case} depth={depth} len={len}");
            }
        }
    }

    #[test]
    fn block_split_matches_sequential_reference_across_blocks() {
        let mut state = 0x1319_8a2e_0370_7344u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for len in [
            511usize, 512, 65_535, 65_536, 65_537, 70_001, 131_073, 262_145,
        ] {
            let bytes: Vec<u8> = (0..len).map(|_| (next() >> 24) as u8).collect();
            for depth in 0..=2 {
                let params = chunk_params(depth);
                let fast: Vec<(usize, usize, u64)> = split_chunks(&bytes, params)
                    .into_iter()
                    .map(|chunk| (chunk.start, chunk.end, chunk.hash))
                    .collect();
                let reference: Vec<(usize, usize, u64)> = split_chunks_reference(&bytes, params)
                    .into_iter()
                    .map(|chunk| (chunk.start, chunk.end, chunk.hash))
                    .collect();
                assert_eq!(fast, reference, "len={len} depth={depth}");
            }
        }
    }
}
