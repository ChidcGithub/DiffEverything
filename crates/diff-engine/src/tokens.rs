use std::hash::BuildHasherDefault;

use crate::chunked::{ChunkLocations, ChunkMap, FNV_OFFSET, FNV_PRIME, U64Hasher};
use crate::myers::{MyersOutcome, myers_diff_limited};
use crate::{AutoDiffEngine, AutoTokenDiff, DiffStrategy, MiddleOp, TokenDiff, TokenEditOp};

const MAX_TOKEN_CANDIDATES: usize = 8;
const MAX_TOKEN_DEPTH: usize = 2;

#[derive(Debug, Clone, Copy)]
struct TokenChunkParams {
    max_tokens: usize,
}

fn token_chunk_params(depth: usize) -> TokenChunkParams {
    match depth {
        0 => TokenChunkParams { max_tokens: 64 },
        1 => TokenChunkParams { max_tokens: 32 },
        _ => TokenChunkParams { max_tokens: 16 },
    }
}

#[inline]
fn mix_token(token: u64) -> u64 {
    let mut value = token.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[inline]
fn hash_tokens(tokens: &[u64]) -> u64 {
    let mut hash = FNV_OFFSET ^ (tokens.len() as u64);
    for &token in tokens {
        hash = (hash ^ mix_token(token)).wrapping_mul(FNV_PRIME);
    }
    hash
}

#[derive(Debug, Clone, Copy)]
struct TokenChunk {
    start: usize,
    end: usize,
    hash: u64,
}

impl TokenChunk {
    #[inline]
    fn len(&self) -> usize {
        self.end - self.start
    }
}

fn rolling_token_hashes(tokens: &[u64]) -> Vec<u64> {
    let mut hashes = Vec::with_capacity(tokens.len());
    let mut hash = 0u64;
    for &token in tokens {
        hash = (hash << 1).wrapping_add(mix_token(token));
        hashes.push(hash);
    }
    hashes
}

fn split_token_chunks(tokens: &[u64], params: TokenChunkParams) -> Vec<TokenChunk> {
    if tokens.is_empty() {
        return Vec::new();
    }
    let hashes = rolling_token_hashes(tokens);
    let mut chunks = Vec::with_capacity(tokens.len() / 8 + 2);
    let mut start = 0usize;
    for index in 0..tokens.len() {
        let is_local_minimum = index > 0
            && hashes[index] < hashes[index - 1]
            && (index + 1 == tokens.len() || hashes[index] <= hashes[index + 1]);
        let end = index + 1;
        if is_local_minimum || end - start >= params.max_tokens {
            chunks.push(TokenChunk {
                start,
                end,
                hash: hash_tokens(&tokens[start..end]),
            });
            start = end;
        }
    }
    if start < tokens.len() {
        chunks.push(TokenChunk {
            start,
            end: tokens.len(),
            hash: hash_tokens(&tokens[start..]),
        });
    }
    chunks
}

#[inline]
fn push_equal(ops: &mut Vec<TokenEditOp>, old_start: usize, new_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(TokenEditOp::Equal {
        old_start: last_old,
        new_start: last_new,
        len: last_len,
    }) = ops.last_mut()
        && *last_old + *last_len == old_start
        && *last_new + *last_len == new_start
    {
        *last_len += len;
        return;
    }
    ops.push(TokenEditOp::Equal {
        old_start,
        new_start,
        len,
    });
}

#[inline]
fn push_delete(ops: &mut Vec<TokenEditOp>, old_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(TokenEditOp::Delete {
        old_start: last_old,
        len: last_len,
    }) = ops.last_mut()
        && *last_old + *last_len == old_start
    {
        *last_len += len;
        return;
    }
    ops.push(TokenEditOp::Delete { old_start, len });
}

#[inline]
fn push_insert(ops: &mut Vec<TokenEditOp>, new_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(TokenEditOp::Insert {
        new_start: last_new,
        len: last_len,
    }) = ops.last_mut()
        && *last_new + *last_len == new_start
    {
        *last_len += len;
        return;
    }
    ops.push(TokenEditOp::Insert { new_start, len });
}

#[derive(Debug, Clone, Copy)]
struct TokenTrim {
    prefix: usize,
    suffix: usize,
    old_middle: usize,
    new_middle: usize,
}

fn trim_tokens(old: &[u64], new: &[u64]) -> TokenTrim {
    if old.len() == new.len() && old.as_ptr() == new.as_ptr() {
        return TokenTrim {
            prefix: old.len(),
            suffix: 0,
            old_middle: 0,
            new_middle: 0,
        };
    }
    let common = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < common && old[prefix] == new[prefix] {
        prefix += 1;
    }
    if prefix == common {
        return TokenTrim {
            prefix,
            suffix: 0,
            old_middle: old.len() - prefix,
            new_middle: new.len() - prefix,
        };
    }
    let max_suffix = common - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - suffix - 1] == new[new.len() - suffix - 1] {
        suffix += 1;
    }
    TokenTrim {
        prefix,
        suffix,
        old_middle: old.len() - prefix - suffix,
        new_middle: new.len() - prefix - suffix,
    }
}

fn exact_token_diff_inner(
    old: &[u64],
    new: &[u64],
    max_distance: usize,
    work_budget: Option<usize>,
) -> Result<TokenDiff, ()> {
    let trimmed = trim_tokens(old, new);
    let mut ops = Vec::new();
    if trimmed.old_middle == 0 && trimmed.new_middle == 0 {
        push_equal(&mut ops, 0, 0, old.len());
        return Ok(TokenDiff {
            ops,
            truncated: false,
        });
    }
    let prefix = trimmed.prefix;
    let suffix = trimmed.suffix;
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    push_equal(&mut ops, 0, 0, prefix);
    if old_middle.is_empty() {
        push_insert(&mut ops, prefix, new_middle.len());
        push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
        return Ok(TokenDiff {
            ops,
            truncated: false,
        });
    }
    if new_middle.is_empty() {
        push_delete(&mut ops, prefix, old_middle.len());
        push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
        return Ok(TokenDiff {
            ops,
            truncated: false,
        });
    }
    if old_middle.len() == 1 && new_middle.len() == 1 && max_distance >= 2 {
        push_delete(&mut ops, prefix, 1);
        push_insert(&mut ops, prefix, 1);
        push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
        return Ok(TokenDiff {
            ops,
            truncated: false,
        });
    }
    match myers_diff_limited(old_middle, new_middle, max_distance, work_budget) {
        MyersOutcome::Diff(middle_ops) => {
            for op in middle_ops {
                match op {
                    MiddleOp::Equal {
                        old_start,
                        new_start,
                        len,
                    } => push_equal(&mut ops, prefix + old_start, prefix + new_start, len),
                    MiddleOp::Delete { old_start, len } => {
                        push_delete(&mut ops, prefix + old_start, len);
                    }
                    MiddleOp::Insert { new_start, len } => {
                        push_insert(&mut ops, prefix + new_start, len);
                    }
                }
            }
            push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
            Ok(TokenDiff {
                ops,
                truncated: false,
            })
        }
        MyersOutcome::DistanceExceeded => {
            push_delete(&mut ops, prefix, old_middle.len());
            push_insert(&mut ops, prefix, new_middle.len());
            push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
            Ok(TokenDiff {
                ops,
                truncated: true,
            })
        }
        MyersOutcome::WorkExceeded => Err(()),
    }
}

fn exact_token_diff(old: &[u64], new: &[u64], max_distance: usize) -> TokenDiff {
    match exact_token_diff_inner(old, new, max_distance, None) {
        Ok(diff) => diff,
        Err(()) => unreachable!("unbounded token Myers cannot exceed work budget"),
    }
}

fn append_shifted(ops: &mut Vec<TokenEditOp>, diff: &TokenDiff, old_base: usize, new_base: usize) {
    for op in &diff.ops {
        match *op {
            TokenEditOp::Equal {
                old_start,
                new_start,
                len,
            } => push_equal(
                ops,
                old_base.saturating_add(old_start),
                new_base.saturating_add(new_start),
                len,
            ),
            TokenEditOp::Delete { old_start, len } => {
                push_delete(ops, old_base.saturating_add(old_start), len);
            }
            TokenEditOp::Insert { new_start, len } => {
                push_insert(ops, new_base.saturating_add(new_start), len);
            }
        }
    }
}

fn replace_gap(
    ops: &mut Vec<TokenEditOp>,
    old: &[u64],
    new: &[u64],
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
    old: &[u64],
    new: &[u64],
    old_base: usize,
    new_base: usize,
    config: &AutoDiffEngine,
    depth: usize,
    ops: &mut Vec<TokenEditOp>,
    truncated: &mut bool,
    stats: &mut TokenChunkStats,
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
    if total <= config.small_file_limit || depth >= MAX_TOKEN_DEPTH {
        if total <= config.small_file_limit {
            let local = exact_token_diff(old, new, config.max_edit_distance);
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
        config,
        depth + 1,
        ops,
        truncated,
        stats,
    );
}

#[derive(Debug, Clone, Copy, Default)]
struct TokenChunkStats {
    chunks: usize,
    anchors: usize,
    small_files: usize,
}

#[allow(clippy::too_many_arguments)]
fn chunked_diff(
    old: &[u64],
    new: &[u64],
    old_base: usize,
    new_base: usize,
    config: &AutoDiffEngine,
    depth: usize,
    ops: &mut Vec<TokenEditOp>,
    truncated: &mut bool,
    stats: &mut TokenChunkStats,
) {
    let params = token_chunk_params(depth);
    let old_chunks = split_token_chunks(old, params);
    let new_chunks = split_token_chunks(new, params);
    stats.chunks += old_chunks.len().saturating_add(new_chunks.len());

    let mut old_map: ChunkMap = ChunkMap::with_capacity_and_hasher(
        old_chunks.len(),
        BuildHasherDefault::<U64Hasher>::default(),
    );
    for (index, chunk) in old_chunks.iter().enumerate() {
        old_map
            .entry(chunk.hash)
            .and_modify(|locations| locations.push(index))
            .or_insert(ChunkLocations::One(index));
    }

    let mut anchors: Vec<(usize, usize)> = Vec::new();
    let mut old_cursor = 0usize;
    for (new_index, new_chunk) in new_chunks.iter().enumerate() {
        let Some(locations) = old_map.get(&new_chunk.hash) else {
            continue;
        };
        let new_slice = &new[new_chunk.start..new_chunk.end];
        let matches = |old_index: usize| {
            let old_chunk = old_chunks[old_index];
            old_chunk.len() == new_chunk.len() && old[old_chunk.start..old_chunk.end] == *new_slice
        };
        match locations {
            ChunkLocations::One(old_index) => {
                if *old_index >= old_cursor && matches(*old_index) {
                    anchors.push((*old_index, new_index));
                    old_cursor = *old_index + 1;
                }
            }
            ChunkLocations::Many(indices) => {
                let start = indices.partition_point(|&index| index < old_cursor);
                for &old_index in indices[start..].iter().take(MAX_TOKEN_CANDIDATES) {
                    if matches(old_index) {
                        anchors.push((old_index, new_index));
                        old_cursor = old_index + 1;
                        break;
                    }
                }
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
        diff_gap(
            &old[old_pos..old_chunk.start],
            &new[new_pos..new_chunk.start],
            old_base.saturating_add(old_pos),
            new_base.saturating_add(new_pos),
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
        config,
        depth,
        ops,
        truncated,
        stats,
    );
}

pub(crate) fn auto_diff_tokens(config: &AutoDiffEngine, old: &[u64], new: &[u64]) -> AutoTokenDiff {
    let trimmed = trim_tokens(old, new);
    let direct = (trimmed.old_middle == 0 && trimmed.new_middle == 0)
        || trimmed.old_middle == 0
        || trimmed.new_middle == 0
        || (trimmed.old_middle == 1 && trimmed.new_middle == 1);
    if direct {
        return AutoTokenDiff {
            diff: exact_token_diff(old, new, config.max_edit_distance),
            strategy: DiffStrategy::Direct,
        };
    }
    let middle_total = trimmed.old_middle.saturating_add(trimmed.new_middle);
    if middle_total <= config.small_file_limit {
        return AutoTokenDiff {
            diff: exact_token_diff(old, new, config.max_edit_distance),
            strategy: DiffStrategy::SmallFile,
        };
    }
    if config.token_exact_work_budget > 0
        && let Ok(diff) = exact_token_diff_inner(
            old,
            new,
            config.max_edit_distance,
            Some(config.token_exact_work_budget),
        )
    {
        return AutoTokenDiff {
            diff,
            strategy: DiffStrategy::SmallFile,
        };
    }

    let prefix = trimmed.prefix;
    let suffix = trimmed.suffix;
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    let mut ops = Vec::new();
    push_equal(&mut ops, 0, 0, prefix);
    let mut truncated = false;
    let mut stats = TokenChunkStats::default();
    chunked_diff(
        old_middle,
        new_middle,
        prefix,
        prefix,
        config,
        0,
        &mut ops,
        &mut truncated,
        &mut stats,
    );
    push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
    AutoTokenDiff {
        diff: TokenDiff { ops, truncated },
        strategy: DiffStrategy::Chunked {
            chunks: stats.chunks,
            anchors: stats.anchors,
            small_files: stats.small_files,
        },
    }
}
