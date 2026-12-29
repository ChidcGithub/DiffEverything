use std::collections::HashSet;
use std::hash::BuildHasherDefault;

use crate::chunked::{Chunk, FNV_OFFSET, FNV_PRIME, U64Hasher, match_chunks};
use crate::myers::{MyersOutcome, myers_diff_limited};
use crate::{AutoDiffEngine, AutoTokenDiff, DiffStrategy, MiddleOp, TokenDiff, TokenEditOp};

const MAX_TOKEN_DEPTH: usize = 2;

#[derive(Debug, Clone, Copy)]
struct TokenChunkParams {
    window: usize,
    max_tokens: usize,
}

fn token_chunk_params(depth: usize) -> TokenChunkParams {
    match depth {
        0 => TokenChunkParams {
            window: 16,
            max_tokens: 64,
        },
        1 => TokenChunkParams {
            window: 8,
            max_tokens: 32,
        },
        _ => TokenChunkParams {
            window: 4,
            max_tokens: 16,
        },
    }
}

#[inline]
fn hash_tokens(tokens: &[u64]) -> u64 {
    let mut hash = FNV_OFFSET ^ (tokens.len() as u64);
    for &token in tokens {
        hash = (hash ^ token).wrapping_mul(FNV_PRIME);
    }
    hash
}

#[inline]
fn rolling_step(gear: u8, token: u64) -> u8 {
    (gear << 1).wrapping_add(token.wrapping_mul(0x9e37_79b9_7f4a_7c15) as u8)
}

struct TokenChunkBuilder<'a> {
    tokens: &'a [u64],
    params: TokenChunkParams,
    chunks: Vec<Chunk>,
    start: usize,
}

impl<'a> TokenChunkBuilder<'a> {
    fn new(tokens: &'a [u64], params: TokenChunkParams) -> Self {
        let capacity = tokens.len() / (params.window * 2 + 1) + 4;
        Self {
            tokens,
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
            hash: hash_tokens(&self.tokens[start..end]),
        });
        self.start = end;
    }

    #[inline]
    fn candidate(&mut self, position: usize) {
        let len = self.tokens.len();
        let max_tokens = self.params.max_tokens;
        loop {
            if self.start >= len {
                return;
            }
            let max_end = (self.start + max_tokens).min(len);
            if position > max_end {
                self.emit(max_end);
                continue;
            }
            if position > self.start {
                self.emit(position);
            }
            return;
        }
    }

    fn finish(mut self) -> Vec<Chunk> {
        let len = self.tokens.len();
        let max_tokens = self.params.max_tokens;
        while self.start < len {
            let end = (self.start + max_tokens).min(len);
            self.emit(end);
        }
        self.chunks
    }
}

fn split_token_chunks_with_mask(
    tokens: &[u64],
    params: TokenChunkParams,
    mask: u8,
) -> (Vec<Chunk>, usize) {
    let mut builder = TokenChunkBuilder::new(tokens, params);
    let mut rolling = 0u8;
    let mut count = 0usize;
    for (index, &token) in tokens.iter().enumerate() {
        rolling = rolling_step(rolling, token);
        if (rolling & mask) == 0 {
            count += 1;
            builder.candidate(index + 1);
        }
    }
    (builder.finish(), count)
}

fn split_token_chunks_local_min(tokens: &[u64], params: TokenChunkParams) -> Vec<Chunk> {
    const MAX_TOKEN_WINDOW: usize = 16;
    const RING_CAP: usize = MAX_TOKEN_WINDOW * 4;
    const RING_MASK: usize = RING_CAP - 1;
    let window = params.window;
    let window_len = window * 2 + 1;
    let mut builder = TokenChunkBuilder::new(tokens, params);
    let mut hash_ring = [0u8; RING_CAP];
    let mut deque_indices = [0usize; RING_CAP];
    let mut deque_hashes = [0u8; RING_CAP];
    let mut head = 0usize;
    let mut tail = 0usize;
    let mut rolling = 0u8;
    for (index, &token) in tokens.iter().enumerate() {
        rolling = rolling_step(rolling, token);
        hash_ring[index & RING_MASK] = rolling;
        let oldest = index.saturating_sub(window_len - 1);
        while head < tail && deque_indices[head & RING_MASK] < oldest {
            head += 1;
        }
        while tail > head && deque_hashes[(tail - 1) & RING_MASK] > rolling {
            tail -= 1;
        }
        deque_indices[tail & RING_MASK] = index;
        deque_hashes[tail & RING_MASK] = rolling;
        tail += 1;
        if index < window * 2 {
            continue;
        }
        let candidate_index = index - window;
        let candidate_hash = hash_ring[candidate_index & RING_MASK];
        let previous_hash = hash_ring[(candidate_index - 1) & RING_MASK];
        if deque_hashes[head & RING_MASK] == candidate_hash && candidate_hash < previous_hash {
            builder.candidate(candidate_index + 1);
        }
    }
    builder.finish()
}

fn acceptable_token_mask(len: usize, params: TokenChunkParams, count: usize) -> bool {
    let min_candidates = len / (params.max_tokens * 4).max(1) + 1;
    count >= min_candidates && !(len >= 8 && count > len / 4)
}

/// Split both token sides with the same candidate mode.
///
/// The fast path checks low bits of a short-window (8-token) gear stream,
/// choosing the sparsest mask that produces enough boundaries on both sides.
/// Repetitive or constant streams that defeat every mask fall back to a
/// fixed-size sliding-window local-minimum scan; keeping the same mode on both
/// sides is required for content-defined boundaries to resynchronise.
fn split_token_chunks_pair(
    old: &[u64],
    new: &[u64],
    params: TokenChunkParams,
) -> (Vec<Chunk>, Vec<Chunk>) {
    for mask in [0x1f, 0x0f, 0x07, 0x03, 0x01] {
        let (old_chunks, old_count) = if old.is_empty() {
            (Vec::new(), 0)
        } else {
            split_token_chunks_with_mask(old, params, mask)
        };
        let (new_chunks, new_count) = if new.is_empty() {
            (Vec::new(), 0)
        } else {
            split_token_chunks_with_mask(new, params, mask)
        };
        if acceptable_token_mask(old.len(), params, old_count)
            && acceptable_token_mask(new.len(), params, new_count)
        {
            return (old_chunks, new_chunks);
        }
    }
    (
        split_token_chunks_local_min(old, params),
        split_token_chunks_local_min(new, params),
    )
}

fn likely_shared_tokens(old: &[u64], new: &[u64]) -> bool {
    if old.is_empty() || new.is_empty() {
        return true;
    }
    let sample_count = old.len().min(2048);
    let step = old.len().div_ceil(sample_count).max(1);
    let mut samples: HashSet<u64, BuildHasherDefault<U64Hasher>> =
        HashSet::with_capacity_and_hasher(sample_count, BuildHasherDefault::default());
    for token in old.iter().step_by(step) {
        samples.insert(*token);
    }
    if samples.is_empty() {
        return true;
    }
    new.iter().any(|token| samples.contains(token))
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
    let (old_chunks, new_chunks) = split_token_chunks_pair(old, new, params);
    stats.chunks += old_chunks.len().saturating_add(new_chunks.len());

    let anchors = match_chunks(
        old,
        new,
        &old_chunks,
        &new_chunks,
        params.max_tokens * 2 + 64,
    );
    stats.anchors += anchors.len();

    if anchors.is_empty() {
        if depth < MAX_TOKEN_DEPTH && likely_shared_tokens(old, new) {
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
    let direct = trimmed.old_middle == 0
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
