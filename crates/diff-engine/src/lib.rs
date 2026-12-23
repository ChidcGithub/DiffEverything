#![forbid(unsafe_code)]
//! `diff-engine` — an experimental zero-dependency diff engine focused on
//! nanosecond-scale fast paths.
//!
//! The engine has three layers:
//!
//! - [`fast_diff`] trims common prefixes and suffixes without allocation using
//!   word-at-a-time XOR scans. This is the hottest path: equality and tiny
//!   append/delete/single-byte edits stay in the hundreds-of-nanoseconds class
//!   or lower.
//! - [`DiffEngine::diff_bytes`] builds a complete edit script from [`EditOp`]s.
//!   It uses [`fast_diff`] to trim the unchanged prefix/suffix, handles pure
//!   insert/delete cases directly, and runs a bounded Myers O((N+M)D) search
//!   over the changed middle. Oversized edit distances fall back to a single
//!   replacement marked `truncated`.
//! - [`AutoDiffEngine`] automatically dispatches between those direct/small
//!   file paths and a content-defined chunked small-file accelerator for large
//!   changed regions.

mod chunked;
mod myers;
mod tokens;

/// Result of a zero-allocation prefix/suffix trim.
///
/// For inputs `old` and `new`, the first `common_prefix` bytes are equal, the
/// last `common_suffix` bytes are equal, and the unchanged prefix/suffix do not
/// overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimmedDiff {
    pub common_prefix: usize,
    pub common_suffix: usize,
    pub old_middle_len: usize,
    pub new_middle_len: usize,
}

impl TrimmedDiff {
    #[inline]
    pub const fn is_equal(&self) -> bool {
        self.old_middle_len == 0 && self.new_middle_len == 0
    }

    /// The changed range in the old input.
    pub fn old_middle<'a>(&self, old: &'a [u8]) -> &'a [u8] {
        let start = self.common_prefix.min(old.len());
        let end = old.len().saturating_sub(self.common_suffix).max(start);
        &old[start..end]
    }

    /// The changed range in the new input.
    pub fn new_middle<'a>(&self, new: &'a [u8]) -> &'a [u8] {
        let start = self.common_prefix.min(new.len());
        let end = new.len().saturating_sub(self.common_suffix).max(start);
        &new[start..end]
    }

    #[inline]
    pub const fn old_changed_len(&self) -> usize {
        self.old_middle_len
    }

    #[inline]
    pub const fn new_changed_len(&self) -> usize {
        self.new_middle_len
    }
}

#[inline(always)]
fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    let mut buffer = [0u8; 8];
    buffer.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(buffer)
}

/// Lower bound on insert/delete edit distance from byte-frequency counts.
///
/// Each insert or delete changes the current byte-count vector by one in L1
/// norm, so reaching the target counts requires at least the L1 distance
/// between the two count vectors. This is a rigorous lower bound and is cheap
/// enough to reject very different large inputs before starting Myers search.
fn byte_count_lower_bound(old: &[u8], new: &[u8]) -> usize {
    let mut counts = [0i64; 256];
    for &byte in old {
        counts[byte as usize] += 1;
    }
    for &byte in new {
        counts[byte as usize] -= 1;
    }
    let l1: u64 = counts.iter().map(|&count| count.unsigned_abs()).sum();
    usize::try_from(l1).unwrap_or(usize::MAX)
}

/// Fastest diff primitive: find the common prefix and suffix with no
/// allocation, scanning eight bytes per iteration.
///
/// - The same slice aliased twice returns immediately without reading bytes.
/// - Equal distinct buffers finish with a single prefix scan.
/// - Pure insertion, deletion and prefix/suffix edits only scan the changed
///   tail/head and leave an empty middle on one side.
#[inline]
pub fn fast_diff(old: &[u8], new: &[u8]) -> TrimmedDiff {
    // Fast path 1: the exact same slice is equal without reading any bytes.
    if old.len() == new.len() && old.as_ptr() == new.as_ptr() {
        return TrimmedDiff {
            common_prefix: old.len(),
            common_suffix: 0,
            old_middle_len: 0,
            new_middle_len: 0,
        };
    }

    let common = old.len().min(new.len());
    let mut prefix = 0usize;
    let mut prefix_done = false;

    while prefix + 8 <= common {
        let difference = read_u64_le(old, prefix) ^ read_u64_le(new, prefix);
        if difference != 0 {
            prefix += (difference.trailing_zeros() >> 3) as usize;
            prefix_done = true;
            break;
        }
        prefix += 8;
    }
    if !prefix_done {
        while prefix < common && old[prefix] == new[prefix] {
            prefix += 1;
        }
    }

    if prefix == common {
        return TrimmedDiff {
            common_prefix: prefix,
            common_suffix: 0,
            old_middle_len: old.len() - prefix,
            new_middle_len: new.len() - prefix,
        };
    }

    let max_suffix = common - prefix;
    let mut suffix = 0usize;
    let mut suffix_done = false;
    while suffix + 8 <= max_suffix {
        let old_offset = old.len() - suffix - 8;
        let new_offset = new.len() - suffix - 8;
        let difference = read_u64_le(old, old_offset) ^ read_u64_le(new, new_offset);
        if difference != 0 {
            suffix += (difference.leading_zeros() >> 3) as usize;
            suffix_done = true;
            break;
        }
        suffix += 8;
    }
    if !suffix_done {
        while suffix < max_suffix && old[old.len() - suffix - 1] == new[new.len() - suffix - 1] {
            suffix += 1;
        }
    }

    TrimmedDiff {
        common_prefix: prefix,
        common_suffix: suffix,
        old_middle_len: old.len() - prefix - suffix,
        new_middle_len: new.len() - prefix - suffix,
    }
}

/// One operation in an edit script. Offsets are relative to the full inputs and
/// operations are emitted in forward order, covering both inputs completely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditOp {
    Equal {
        old_start: usize,
        new_start: usize,
        len: usize,
    },
    Delete {
        old_start: usize,
        len: usize,
    },
    Insert {
        new_start: usize,
        len: usize,
    },
}

impl EditOp {
    #[inline]
    pub const fn is_equal(&self) -> bool {
        matches!(self, Self::Equal { .. })
    }
}

/// A complete edit script with the engine's fallback marker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    pub ops: Vec<EditOp>,
    /// True when the configured Myers edit-distance cap was exceeded and the
    /// changed middle was emitted as one replacement fallback.
    pub truncated: bool,
}

impl Diff {
    #[inline]
    pub fn is_equal(&self) -> bool {
        self.ops.iter().all(EditOp::is_equal)
    }

    /// Number of bytes deleted and inserted (excluding equal runs).
    pub fn edit_cost(&self) -> usize {
        self.ops
            .iter()
            .map(|op| match op {
                EditOp::Equal { .. } => 0,
                EditOp::Delete { len, .. } | EditOp::Insert { len, .. } => *len,
            })
            .sum()
    }

    /// Apply this edit script to `old`, producing the reconstructed new bytes.
    pub fn apply(&self, old: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut old_cursor = 0usize;
        for op in &self.ops {
            match *op {
                EditOp::Equal {
                    old_start,
                    new_start: _,
                    len,
                } => {
                    if old_start != old_cursor {
                        return None;
                    }
                    let end = old_start.checked_add(len)?;
                    out.extend_from_slice(old.get(old_start..end)?);
                    old_cursor = end;
                }
                EditOp::Delete { old_start, len } => {
                    if old_start != old_cursor {
                        return None;
                    }
                    old_cursor = old_start.checked_add(len)?;
                    if old_cursor > old.len() {
                        return None;
                    }
                }
                EditOp::Insert { new_start: _, len } => {
                    // Insert content is supplied by the caller via `apply_with`.
                    let _ = len;
                    return None;
                }
            }
        }
        if old_cursor != old.len() {
            return None;
        }
        Some(out)
    }

    /// Apply this edit script using an explicit mapping for inserted bytes.
    ///
    /// Returns the reconstructed new buffer if the old side is covered
    /// contiguously and all insert offsets are consistent with the new side.
    pub fn apply_with_inserts(&self, old: &[u8], new: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(new.len());
        let mut old_cursor = 0usize;
        let mut new_cursor = 0usize;
        for op in &self.ops {
            match *op {
                EditOp::Equal {
                    old_start,
                    new_start,
                    len,
                } => {
                    if old_start != old_cursor || new_start != new_cursor {
                        return None;
                    }
                    let old_end = old_start.checked_add(len)?;
                    let new_end = new_start.checked_add(len)?;
                    if old.get(old_start..old_end)? != new.get(new_start..new_end)? {
                        return None;
                    }
                    out.extend_from_slice(old.get(old_start..old_end)?);
                    old_cursor = old_end;
                    new_cursor = new_end;
                }
                EditOp::Delete { old_start, len } => {
                    if old_start != old_cursor {
                        return None;
                    }
                    let old_end = old_start.checked_add(len)?;
                    if old_end > old.len() {
                        return None;
                    }
                    old_cursor = old_end;
                }
                EditOp::Insert { new_start, len } => {
                    if new_start != new_cursor {
                        return None;
                    }
                    let new_end = new_start.checked_add(len)?;
                    out.extend_from_slice(new.get(new_start..new_end)?);
                    new_cursor = new_end;
                }
            }
        }
        if old_cursor != old.len() || new_cursor != new.len() || out != new {
            return None;
        }
        Some(out)
    }
}

/// Configurable diff engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffEngine {
    /// Maximum Myers edit distance before falling back to one replacement.
    pub max_edit_distance: usize,
}

impl Default for DiffEngine {
    fn default() -> Self {
        Self {
            max_edit_distance: 1024,
        }
    }
}

impl DiffEngine {
    pub const fn new() -> Self {
        Self {
            max_edit_distance: 1024,
        }
    }

    pub const fn with_max_edit_distance(max_edit_distance: usize) -> Self {
        Self { max_edit_distance }
    }

    /// The allocation-free prefix/suffix diff primitive.
    #[inline]
    pub fn fast_diff(&self, old: &[u8], new: &[u8]) -> TrimmedDiff {
        fast_diff(old, new)
    }

    /// Append the edit script for `old..new` into `ops`, shifting offsets by
    /// `old_base` / `new_base`. Returns the `truncated` flag.
    fn diff_into(
        &self,
        old: &[u8],
        new: &[u8],
        ops: &mut Vec<EditOp>,
        old_base: usize,
        new_base: usize,
    ) -> bool {
        let trimmed = fast_diff(old, new);
        if trimmed.is_equal() {
            push_equal(ops, old_base, new_base, old.len());
            return false;
        }

        let prefix = trimmed.common_prefix;
        let suffix = trimmed.common_suffix;
        let old_middle = &old[prefix..old.len() - suffix];
        let new_middle = &new[prefix..new.len() - suffix];

        push_equal(ops, old_base, new_base, prefix);
        if old_middle.is_empty() {
            push_insert(ops, new_base + prefix, new_middle.len());
            push_equal(
                ops,
                old_base + old.len() - suffix,
                new_base + new.len() - suffix,
                suffix,
            );
            return false;
        }
        if new_middle.is_empty() {
            push_delete(ops, old_base + prefix, old_middle.len());
            push_equal(
                ops,
                old_base + old.len() - suffix,
                new_base + new.len() - suffix,
                suffix,
            );
            return false;
        }
        // Single-byte substitution is the common case after prefix/suffix
        // trimming; emit the minimal delete+insert without building a trace.
        if old_middle.len() == 1 && new_middle.len() == 1 && self.max_edit_distance >= 2 {
            push_delete(ops, old_base + prefix, 1);
            push_insert(ops, new_base + prefix, 1);
            push_equal(
                ops,
                old_base + old.len() - suffix,
                new_base + new.len() - suffix,
                suffix,
            );
            return false;
        }

        let aligned_upper = if old_middle.len() == new_middle.len() {
            myers::aligned_upper_bound_bytes(old_middle, new_middle, self.max_edit_distance)
        } else {
            None
        };
        if aligned_upper.is_none()
            && self.max_edit_distance > 0
            && old_middle.len().saturating_add(new_middle.len()) >= 1024
            && byte_count_lower_bound(old_middle, new_middle) > self.max_edit_distance
        {
            push_delete(ops, old_base + prefix, old_middle.len());
            push_insert(ops, new_base + prefix, new_middle.len());
            push_equal(
                ops,
                old_base + old.len() - suffix,
                new_base + new.len() - suffix,
                suffix,
            );
            return true;
        }

        match myers::myers_diff_bytes_with_upper(
            old_middle,
            new_middle,
            self.max_edit_distance,
            Some(aligned_upper),
        ) {
            Some(middle_ops) => {
                for op in middle_ops {
                    match op {
                        MiddleOp::Equal {
                            old_start,
                            new_start,
                            len,
                        } => {
                            push_equal(
                                ops,
                                old_base + prefix + old_start,
                                new_base + prefix + new_start,
                                len,
                            );
                        }
                        MiddleOp::Delete { old_start, len } => {
                            push_delete(ops, old_base + prefix + old_start, len);
                        }
                        MiddleOp::Insert { new_start, len } => {
                            push_insert(ops, new_base + prefix + new_start, len);
                        }
                    }
                }
                push_equal(
                    ops,
                    old_base + old.len() - suffix,
                    new_base + new.len() - suffix,
                    suffix,
                );
                false
            }
            None => {
                push_delete(ops, old_base + prefix, old_middle.len());
                push_insert(ops, new_base + prefix, new_middle.len());
                push_equal(
                    ops,
                    old_base + old.len() - suffix,
                    new_base + new.len() - suffix,
                    suffix,
                );
                true
            }
        }
    }

    /// Compute a full edit script.
    pub fn diff_bytes(&self, old: &[u8], new: &[u8]) -> Diff {
        let mut ops = Vec::new();
        let truncated = self.diff_into(old, new, &mut ops, 0, 0);
        Diff { ops, truncated }
    }

    #[inline]
    pub(crate) fn diff_bytes_into(
        &self,
        old: &[u8],
        new: &[u8],
        ops: &mut Vec<EditOp>,
        old_base: usize,
        new_base: usize,
    ) -> bool {
        self.diff_into(old, new, ops, old_base, new_base)
    }
}

/// Strategy selected automatically by [`AutoDiffEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffStrategy {
    /// Equal inputs, one-sided edits and single-byte substitutions handled by
    /// the direct fast paths.
    Direct,
    /// A changed middle within the small-file limit handled by bounded Myers.
    SmallFile,
    /// A larger changed middle split into content-defined small files; gaps
    /// between verified anchors were diffed by the small-file engine.
    Chunked {
        chunks: usize,
        anchors: usize,
        small_files: usize,
    },
}

/// Result of [`AutoDiffEngine::diff`], including the selected strategy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoDiff {
    pub diff: Diff,
    pub strategy: DiffStrategy,
}

impl AutoDiff {
    #[inline]
    pub fn into_diff(self) -> Diff {
        self.diff
    }
}

/// One operation in a token-sequence edit script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenEditOp {
    Equal {
        old_start: usize,
        new_start: usize,
        len: usize,
    },
    Delete {
        old_start: usize,
        len: usize,
    },
    Insert {
        new_start: usize,
        len: usize,
    },
}

impl TokenEditOp {
    #[inline]
    pub const fn is_equal(&self) -> bool {
        matches!(self, Self::Equal { .. })
    }
}

/// A complete token-sequence edit script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokenDiff {
    pub ops: Vec<TokenEditOp>,
    pub truncated: bool,
}

impl TokenDiff {
    #[inline]
    pub fn is_equal(&self) -> bool {
        self.ops.iter().all(TokenEditOp::is_equal)
    }

    pub fn edit_cost(&self) -> usize {
        self.ops
            .iter()
            .map(|op| match op {
                TokenEditOp::Equal { .. } => 0,
                TokenEditOp::Delete { len, .. } | TokenEditOp::Insert { len, .. } => *len,
            })
            .sum()
    }
}

/// Result of [`AutoDiffEngine::diff_tokens`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoTokenDiff {
    pub diff: TokenDiff,
    pub strategy: DiffStrategy,
}

impl AutoTokenDiff {
    #[inline]
    pub fn into_diff(self) -> TokenDiff {
        self.diff
    }
}

/// Automatic diff engine dispatcher.
///
/// Small or localized differences stay on the direct/Meyers fast paths. Once
/// the changed middle exceeds `small_file_limit`, the engine switches to the
/// small-file accelerator: content-defined chunks are matched between both
/// sides and only the small gaps between anchors are diffed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoDiffEngine {
    /// Maximum Myers edit distance for each small-file comparison.
    pub max_edit_distance: usize,
    /// Changed-middle size at which the chunked small-file path activates.
    pub small_file_limit: usize,
    /// Work budget for trying exact token Myers before switching to small
    /// files. Keeps large sparse line diffs minimal while bounding dense ones.
    pub token_exact_work_budget: usize,
}

impl Default for AutoDiffEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoDiffEngine {
    pub const fn new() -> Self {
        Self {
            max_edit_distance: 1024,
            small_file_limit: 4 * 1024,
            token_exact_work_budget: 16_000_000,
        }
    }

    pub const fn with_max_edit_distance(mut self, max_edit_distance: usize) -> Self {
        self.max_edit_distance = max_edit_distance;
        self
    }

    pub const fn with_small_file_limit(mut self, small_file_limit: usize) -> Self {
        self.small_file_limit = small_file_limit;
        self
    }

    pub const fn with_token_exact_work_budget(mut self, work_budget: usize) -> Self {
        self.token_exact_work_budget = work_budget;
        self
    }

    /// Compare inputs and report which engine path was selected.
    pub fn diff(&self, old: &[u8], new: &[u8]) -> AutoDiff {
        let trimmed = fast_diff(old, new);
        let exact = DiffEngine::with_max_edit_distance(self.max_edit_distance);
        let direct = trimmed.is_equal()
            || trimmed.old_middle_len == 0
            || trimmed.new_middle_len == 0
            || (trimmed.old_middle_len == 1 && trimmed.new_middle_len == 1);
        if direct {
            return AutoDiff {
                diff: exact.diff_bytes(old, new),
                strategy: DiffStrategy::Direct,
            };
        }

        let middle_total = trimmed
            .old_middle_len
            .saturating_add(trimmed.new_middle_len);
        if middle_total <= self.small_file_limit {
            return AutoDiff {
                diff: exact.diff_bytes(old, new),
                strategy: DiffStrategy::SmallFile,
            };
        }

        let prefix = trimmed.common_prefix;
        let suffix = trimmed.common_suffix;
        let old_middle = trimmed.old_middle(old);
        let new_middle = trimmed.new_middle(new);
        let mut ops = Vec::new();
        push_equal(&mut ops, 0, 0, prefix);
        let mut truncated = false;
        let stats = chunked::diff_chunked(
            old_middle,
            new_middle,
            prefix,
            prefix,
            self,
            &mut ops,
            &mut truncated,
        );
        push_equal(&mut ops, old.len() - suffix, new.len() - suffix, suffix);
        AutoDiff {
            diff: Diff { ops, truncated },
            strategy: DiffStrategy::Chunked {
                chunks: stats.chunks,
                anchors: stats.anchors,
                small_files: stats.small_files,
            },
        }
    }

    /// Convenience wrapper returning only the edit script.
    #[inline]
    pub fn diff_bytes(&self, old: &[u8], new: &[u8]) -> Diff {
        self.diff(old, new).diff
    }

    /// Compare two token sequences (for example interned line IDs) with the
    /// same automatic direct/small-file/chunked dispatch.
    pub fn diff_tokens(&self, old: &[u64], new: &[u64]) -> AutoTokenDiff {
        tokens::auto_diff_tokens(self, old, new)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MiddleOp {
    Equal {
        old_start: usize,
        new_start: usize,
        len: usize,
    },
    Delete {
        old_start: usize,
        len: usize,
    },
    Insert {
        new_start: usize,
        len: usize,
    },
}

#[inline]
pub(crate) fn push_equal(ops: &mut Vec<EditOp>, old_start: usize, new_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(EditOp::Equal {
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
    ops.push(EditOp::Equal {
        old_start,
        new_start,
        len,
    });
}

#[inline]
pub(crate) fn push_delete(ops: &mut Vec<EditOp>, old_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(EditOp::Delete {
        old_start: last_old,
        len: last_len,
    }) = ops.last_mut()
        && *last_old + *last_len == old_start
    {
        *last_len += len;
        return;
    }
    ops.push(EditOp::Delete { old_start, len });
}

#[inline]
pub(crate) fn push_insert(ops: &mut Vec<EditOp>, new_start: usize, len: usize) {
    if len == 0 {
        return;
    }
    if let Some(EditOp::Insert {
        new_start: last_new,
        len: last_len,
    }) = ops.last_mut()
        && *last_new + *last_len == new_start
    {
        *last_len += len;
        return;
    }
    ops.push(EditOp::Insert { new_start, len });
}

/// Convenience wrapper using the default exact engine.
#[inline]
pub fn diff_bytes(old: &[u8], new: &[u8]) -> Diff {
    DiffEngine::new().diff_bytes(old, new)
}

/// Convenience wrapper for the automatic adaptive engine.
#[inline]
pub fn auto_diff(old: &[u8], new: &[u8]) -> AutoDiff {
    AutoDiffEngine::new().diff(old, new)
}

/// Convenience wrapper for automatic token-sequence dispatch.
#[inline]
pub fn auto_diff_tokens(old: &[u64], new: &[u64]) -> AutoTokenDiff {
    AutoDiffEngine::new().diff_tokens(old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indel_distance(old: &[u8], new: &[u8]) -> usize {
        let mut previous: Vec<usize> = (0..=new.len()).collect();
        let mut current = vec![0usize; new.len() + 1];
        for (i, &old_byte) in old.iter().enumerate() {
            current[0] = i + 1;
            for (j, &new_byte) in new.iter().enumerate() {
                let replace = previous[j] + usize::from(old_byte != new_byte) * 2;
                current[j + 1] = (previous[j + 1] + 1).min(current[j] + 1).min(replace);
            }
            std::mem::swap(&mut previous, &mut current);
        }
        previous[new.len()]
    }

    #[test]
    fn byte_count_lower_bound_never_exceeds_edit_distance() {
        let mut inputs: Vec<Vec<u8>> = vec![Vec::new()];
        for length in 1..=5 {
            for bits in 0..(1usize << length) {
                inputs.push(
                    (0..length)
                        .map(|index| ((bits >> index) & 1) as u8)
                        .collect(),
                );
            }
        }
        for old in &inputs {
            for new in &inputs {
                assert!(
                    byte_count_lower_bound(old, new) <= indel_distance(old, new),
                    "old={old:?} new={new:?}"
                );
            }
        }
    }
}
