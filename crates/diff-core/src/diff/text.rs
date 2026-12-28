use crate::model::{InlineSpan, LineEnding, TextDiff, TextHunk, TextLine, TextTag};
use diff_engine::{AutoDiffEngine, TokenEditOp};
use similar::{Algorithm, ChangeTag, TextDiff as SimilarDiff};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Fast deterministic hasher for line-string map keys. Hash-map iteration order
/// is never observed, and equality still compares full strings.
#[derive(Default)]
struct LineHasher(u64);

impl Hasher for LineHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut value = self.0;
        value ^= value >> 33;
        value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
        value ^ (value >> 33)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut hash = self.0 ^ 0x9e37_79b9_7f4a_7c15 ^ (bytes.len() as u64);
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            hash ^= u64::from_ne_bytes(*chunk);
            hash = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            hash = hash.rotate_left(29);
        }
        for &byte in remainder {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        self.0 = hash;
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.write(&[value]);
    }
}

type LineMap<'a, V> = HashMap<&'a str, V, BuildHasherDefault<LineHasher>>;

#[inline]
fn line_map_with_capacity<'a, V>(capacity: usize) -> LineMap<'a, V> {
    LineMap::with_capacity_and_hasher(capacity, BuildHasherDefault::default())
}

/// Split text into lines the same way `similar`'s line tokenizer does:
/// `\r\n`, `\n`, and bare `\r` all terminate a line, and terminators stay
/// attached to the line they end.
fn split_lines_inclusive(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        let Some(offset) = memchr::memchr2(b'\r', b'\n', &bytes[index..]) else {
            break;
        };
        let terminator = index + offset;
        if bytes[terminator] == b'\r'
            && terminator + 1 < bytes.len()
            && bytes[terminator + 1] == b'\n'
        {
            lines.push(&text[line_start..terminator + 2]);
            index = terminator + 2;
        } else {
            lines.push(&text[line_start..=terminator]);
            index = terminator + 1;
        }
        line_start = index;
    }
    if line_start < text.len() {
        lines.push(&text[line_start..]);
    }
    lines
}

/// Strip exactly one line terminator, keeping any literal `\r` that belongs to
/// the line body before its terminator.
fn split_line_ending(line: &str) -> (&str, LineEnding) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, LineEnding::Crlf)
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, LineEnding::Lf)
    } else if let Some(body) = line.strip_suffix('\r') {
        (body, LineEnding::Cr)
    } else {
        (line, LineEnding::NoNewline)
    }
}

/// Compare two decoded strings line-by-line, keeping a few lines of context
/// around every changed region.
fn byte_difference_ratio(left: &str, right: &str) -> f64 {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let left_len = left.len() as f64;
    let right_len = right.len() as f64;
    if left.is_empty() && right.is_empty() {
        return 0.0;
    }
    if left.is_empty() || right.is_empty() {
        return 1.0;
    }
    let common = left.len().min(right.len());
    let mut changed = left.len().abs_diff(right.len()) as u64;
    let mut index = 0usize;
    while index + 8 <= common {
        let a = u64::from_ne_bytes([
            left[index],
            left[index + 1],
            left[index + 2],
            left[index + 3],
            left[index + 4],
            left[index + 5],
            left[index + 6],
            left[index + 7],
        ]);
        let b = u64::from_ne_bytes([
            right[index],
            right[index + 1],
            right[index + 2],
            right[index + 3],
            right[index + 4],
            right[index + 5],
            right[index + 6],
            right[index + 7],
        ]);
        if a != b {
            let xor = a ^ b;
            changed += xor.to_ne_bytes().iter().filter(|byte| **byte != 0).count() as u64;
        }
        index += 8;
    }
    while index < common {
        if left[index] != right[index] {
            changed += 1;
        }
        index += 1;
    }
    let changed = changed as f64;
    ((changed / left_len + changed / right_len) / 2.0).clamp(0.0, 1.0)
}

pub fn compare_text(left: &str, right: &str, context: usize, max_hunks: usize) -> TextDiff {
    compare_text_impl(left, right, left, right, context, max_hunks)
}

/// Compare with whitespace/case normalization. The normalized text is used
/// only for matching lines; the report still displays the original lines.
pub fn compare_text_options(
    left: &str,
    right: &str,
    context: usize,
    max_hunks: usize,
    ignore_whitespace: bool,
    ignore_case: bool,
) -> TextDiff {
    if !ignore_whitespace && !ignore_case {
        return compare_text(left, right, context, max_hunks);
    }
    let normalized_left = normalize_for_compare(left, ignore_whitespace, ignore_case);
    let normalized_right = normalize_for_compare(right, ignore_whitespace, ignore_case);
    compare_text_impl(
        &normalized_left,
        &normalized_right,
        left,
        right,
        context,
        max_hunks,
    )
}

fn normalize_for_compare(text: &str, ignore_whitespace: bool, ignore_case: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for line in split_lines_inclusive(text) {
        let (body, ending) = split_line_ending(line);
        let mut body = if ignore_case {
            body.to_lowercase()
        } else {
            body.to_string()
        };
        if ignore_whitespace {
            body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        out.push_str(&body);
        // Line-ending style is normalized, but a missing final newline is a
        // real difference and must stay visible to the line diff.
        if ending != LineEnding::NoNewline {
            out.push('\n');
        }
    }
    out
}

fn common_prefix_bytes(left: &[u8], right: &[u8]) -> usize {
    let max = left.len().min(right.len());
    let mut index = 0usize;
    while index + 64 <= max {
        if left[index..index + 64] != right[index..index + 64] {
            break;
        }
        index += 64;
    }
    while index < max && left[index] == right[index] {
        index += 1;
    }
    index
}

fn common_suffix_bytes(left: &[u8], right: &[u8]) -> usize {
    let max = left.len().min(right.len());
    let mut matched = 0usize;
    while matched + 64 <= max {
        let left_end = left.len() - matched;
        let right_end = right.len() - matched;
        if left[left_end - 64..left_end] != right[right_end - 64..right_end] {
            break;
        }
        matched += 64;
    }
    while matched < max && left[left.len() - 1 - matched] == right[right.len() - 1 - matched] {
        matched += 1;
    }
    matched
}

fn count_lines(bytes: &[u8]) -> usize {
    let mut count = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        let Some(offset) = memchr::memchr2(b'\r', b'\n', &bytes[index..]) else {
            break;
        };
        let terminator = index + offset;
        index = if bytes[terminator] == b'\r'
            && terminator + 1 < bytes.len()
            && bytes[terminator + 1] == b'\n'
        {
            terminator + 2
        } else {
            terminator + 1
        };
        count += 1;
    }
    if index < bytes.len() {
        count += 1;
    }
    count
}

fn is_line_boundary(bytes: &[u8], position: usize) -> bool {
    if position == 0 || position >= bytes.len() {
        return true;
    }
    match bytes[position - 1] {
        b'\n' => true,
        b'\r' => bytes[position] != b'\n',
        _ => false,
    }
}

fn is_line_start(bytes: &[u8], position: usize) -> bool {
    position == 0 || (position < bytes.len() && is_line_boundary(bytes, position))
}

fn line_start_before_index(bytes: &[u8], index: usize) -> usize {
    let search = &bytes[..index.min(bytes.len())];
    memchr::memrchr2(b'\r', b'\n', search)
        .map(|position| position + 1)
        .unwrap_or(0)
}

fn previous_line_start(bytes: &[u8], end: usize) -> usize {
    if end == 0 {
        return 0;
    }
    let mut content_end = end;
    if bytes[content_end - 1] == b'\n' {
        content_end -= 1;
        if content_end > 0 && bytes[content_end - 1] == b'\r' {
            content_end -= 1;
        }
    } else if bytes[content_end - 1] == b'\r' {
        content_end -= 1;
    }
    line_start_before_index(bytes, content_end)
}

fn advance_lines(bytes: &[u8], mut position: usize, lines: usize) -> usize {
    for _ in 0..lines {
        if position >= bytes.len() {
            return bytes.len();
        }
        let Some(offset) = memchr::memchr2(b'\r', b'\n', &bytes[position..]) else {
            return bytes.len();
        };
        let terminator = position + offset;
        position = if bytes[terminator] == b'\r'
            && terminator + 1 < bytes.len()
            && bytes[terminator + 1] == b'\n'
        {
            terminator + 2
        } else {
            terminator + 1
        };
    }
    position
}

#[derive(Debug, Clone, Copy)]
struct LineChange {
    tag: ChangeTag,
    old_index: Option<usize>,
    new_index: Option<usize>,
}

impl LineChange {
    fn tag(&self) -> ChangeTag {
        self.tag
    }

    fn old_index(&self) -> Option<usize> {
        self.old_index
    }

    fn new_index(&self) -> Option<usize> {
        self.new_index
    }
}

fn emit_lines(
    changes: &mut Vec<LineChange>,
    tag: ChangeTag,
    old_start: usize,
    new_start: usize,
    len: usize,
) {
    match tag {
        ChangeTag::Equal => {
            for offset in 0..len {
                changes.push(LineChange {
                    tag,
                    old_index: Some(old_start + offset),
                    new_index: Some(new_start + offset),
                });
            }
        }
        ChangeTag::Delete => {
            for offset in 0..len {
                changes.push(LineChange {
                    tag,
                    old_index: Some(old_start + offset),
                    new_index: None,
                });
            }
        }
        ChangeTag::Insert => {
            for offset in 0..len {
                changes.push(LineChange {
                    tag,
                    old_index: None,
                    new_index: Some(new_start + offset),
                });
            }
        }
    }
}

enum DiffTask {
    Range(usize, usize, usize, usize),
    Equal(usize, usize, usize),
}

fn append_line_diff_ops(
    changes: &mut Vec<LineChange>,
    ops: Vec<similar::DiffOp>,
    old_base: usize,
    new_base: usize,
) {
    for op in ops {
        match op {
            similar::DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => emit_lines(
                changes,
                ChangeTag::Equal,
                old_base + old_index,
                new_base + new_index,
                len,
            ),
            similar::DiffOp::Delete {
                old_index, old_len, ..
            } => emit_lines(changes, ChangeTag::Delete, old_base + old_index, 0, old_len),
            similar::DiffOp::Insert {
                new_index, new_len, ..
            } => emit_lines(changes, ChangeTag::Insert, 0, new_base + new_index, new_len),
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                emit_lines(changes, ChangeTag::Delete, old_base + old_index, 0, old_len);
                emit_lines(changes, ChangeTag::Insert, 0, new_base + new_index, new_len);
            }
        }
    }
}

/// Diff a large range that has no unique line anchors by interning exact line
/// IDs and letting `diff-engine` split the token sequence into small files.
/// This preserves matching repeated lines instead of replacing the whole range.
fn append_token_chunk_diff(
    changes: &mut Vec<LineChange>,
    left: &[&str],
    right: &[&str],
    old_lo: usize,
    old_end: usize,
    new_lo: usize,
    new_end: usize,
) {
    let old_len = old_end - old_lo;
    let new_len = new_end - new_lo;
    let mut ids: LineMap<'_, u64> = line_map_with_capacity(old_len.saturating_add(new_len));
    let mut next_id = 0u64;
    let mut old_ids = Vec::with_capacity(old_len);
    for &line in &left[old_lo..old_end] {
        let id = *ids.entry(line).or_insert_with(|| {
            let id = next_id;
            next_id += 1;
            id
        });
        old_ids.push(id);
    }
    let mut new_ids = Vec::with_capacity(new_len);
    for &line in &right[new_lo..new_end] {
        let id = *ids.entry(line).or_insert_with(|| {
            let id = next_id;
            next_id += 1;
            id
        });
        new_ids.push(id);
    }
    let auto = AutoDiffEngine::new().diff_tokens(&old_ids, &new_ids);
    for op in auto.diff.ops {
        match op {
            TokenEditOp::Equal {
                old_start,
                new_start,
                len,
            } => emit_lines(
                changes,
                ChangeTag::Equal,
                old_lo + old_start,
                new_lo + new_start,
                len,
            ),
            TokenEditOp::Delete { old_start, len } => {
                emit_lines(changes, ChangeTag::Delete, old_lo + old_start, 0, len);
            }
            TokenEditOp::Insert { new_start, len } => {
                emit_lines(changes, ChangeTag::Insert, 0, new_lo + new_start, len);
            }
        }
    }
}

/// Patience diff over already split lines with a bounded fallback. Unlike the
/// `similar` implementation, anchors are matched with an LIS over lines unique
/// on both sides, avoiding a Myers pass over every unique line. That keeps
/// large files with tens of thousands of insertions/deletions near-linear.
fn fast_line_diff(left: &[&str], right: &[&str]) -> Vec<LineChange> {
    let mut changes = Vec::with_capacity(left.len().saturating_add(right.len()));
    let mut stack = vec![DiffTask::Range(0, left.len(), 0, right.len())];
    while let Some(task) = stack.pop() {
        match task {
            DiffTask::Equal(old_start, new_start, len) => {
                emit_lines(&mut changes, ChangeTag::Equal, old_start, new_start, len);
            }
            DiffTask::Range(mut old_lo, old_hi, mut new_lo, new_hi) => {
                while old_lo < old_hi && new_lo < new_hi && left[old_lo] == right[new_lo] {
                    changes.push(LineChange {
                        tag: ChangeTag::Equal,
                        old_index: Some(old_lo),
                        new_index: Some(new_lo),
                    });
                    old_lo += 1;
                    new_lo += 1;
                }
                let mut old_end = old_hi;
                let mut new_end = new_hi;
                while old_end > old_lo
                    && new_end > new_lo
                    && left[old_end - 1] == right[new_end - 1]
                {
                    old_end -= 1;
                    new_end -= 1;
                }
                let suffix_len = old_hi - old_end;
                if suffix_len > 0 {
                    stack.push(DiffTask::Equal(old_end, new_end, suffix_len));
                }
                if old_end == old_lo && new_end == new_lo {
                    continue;
                }
                if old_end == old_lo {
                    emit_lines(&mut changes, ChangeTag::Insert, 0, new_lo, new_end - new_lo);
                    continue;
                }
                if new_end == new_lo {
                    emit_lines(&mut changes, ChangeTag::Delete, old_lo, 0, old_end - old_lo);
                    continue;
                }
                let old_len = old_end - old_lo;
                let new_len = new_end - new_lo;
                if old_len == 1 && new_len == 1 {
                    // Single-line replacement is the most common hunk in
                    // modified files; avoid the generic Myers setup.
                    emit_lines(&mut changes, ChangeTag::Delete, old_lo, 0, 1);
                    emit_lines(&mut changes, ChangeTag::Insert, 0, new_lo, 1);
                    continue;
                }
                if old_len.saturating_add(new_len) <= 8192 {
                    let ops = similar::capture_diff_slices(
                        Algorithm::Myers,
                        &left[old_lo..old_end],
                        &right[new_lo..new_end],
                    );
                    append_line_diff_ops(&mut changes, ops, old_lo, new_lo);
                    continue;
                }

                let mut left_unique: LineMap<'_, Option<usize>> = line_map_with_capacity(old_len);
                for (offset, line) in left[old_lo..old_end].iter().enumerate() {
                    left_unique
                        .entry(*line)
                        .and_modify(|index| *index = None)
                        .or_insert(Some(old_lo + offset));
                }
                let mut right_unique: LineMap<'_, Option<usize>> = line_map_with_capacity(new_len);
                for (offset, line) in right[new_lo..new_end].iter().enumerate() {
                    right_unique
                        .entry(*line)
                        .and_modify(|index| *index = None)
                        .or_insert(Some(new_lo + offset));
                }
                let mut pairs: Vec<(usize, usize)> = Vec::new();
                for (offset, line) in right[new_lo..new_end].iter().enumerate() {
                    let right_index = new_lo + offset;
                    if !matches!(
                        right_unique.get(line),
                        Some(Some(index)) if *index == right_index
                    ) {
                        continue;
                    }
                    if let Some(Some(left_index)) = left_unique.get(line) {
                        pairs.push((*left_index, right_index));
                    }
                }
                if pairs.is_empty() {
                    // No unique anchors on both sides: split the token sequence
                    // into content-defined small files instead of replacing
                    // the whole range, keeping repeated matching lines.
                    append_token_chunk_diff(
                        &mut changes,
                        left,
                        right,
                        old_lo,
                        old_end,
                        new_lo,
                        new_end,
                    );
                    continue;
                }
                let mut tails: Vec<usize> = Vec::new();
                let mut previous = vec![usize::MAX; pairs.len()];
                for (index, &(left_index, _)) in pairs.iter().enumerate() {
                    let position = tails
                        .binary_search_by(|&tail| pairs[tail].0.cmp(&left_index))
                        .unwrap_or_else(|position| position);
                    if position > 0 {
                        previous[index] = tails[position - 1];
                    }
                    if position == tails.len() {
                        tails.push(index);
                    } else {
                        tails[position] = index;
                    }
                }
                let mut anchors = Vec::new();
                let mut cursor = tails.last().copied();
                while let Some(index) = cursor {
                    anchors.push(pairs[index]);
                    cursor = (previous[index] != usize::MAX).then_some(previous[index]);
                }
                anchors.reverse();

                let mut tasks = Vec::new();
                let mut equal_run: Option<(usize, usize, usize)> = None;
                let mut old_cursor = old_lo;
                let mut new_cursor = new_lo;
                for &(anchor_old, anchor_new) in &anchors {
                    if anchor_old > old_cursor || anchor_new > new_cursor {
                        if let Some((old_start, new_start, len)) = equal_run.take() {
                            tasks.push(DiffTask::Equal(old_start, new_start, len));
                        }
                        tasks.push(DiffTask::Range(
                            old_cursor, anchor_old, new_cursor, anchor_new,
                        ));
                    }
                    match &mut equal_run {
                        Some((old_start, new_start, len))
                            if *old_start + *len == anchor_old
                                && *new_start + *len == anchor_new =>
                        {
                            *len += 1;
                        }
                        _ => {
                            if let Some((old_start, new_start, len)) = equal_run.take() {
                                tasks.push(DiffTask::Equal(old_start, new_start, len));
                            }
                            equal_run = Some((anchor_old, anchor_new, 1));
                        }
                    }
                    old_cursor = anchor_old + 1;
                    new_cursor = anchor_new + 1;
                }
                if let Some((old_start, new_start, len)) = equal_run.take() {
                    tasks.push(DiffTask::Equal(old_start, new_start, len));
                }
                if old_cursor < old_end || new_cursor < new_end {
                    tasks.push(DiffTask::Range(old_cursor, old_end, new_cursor, new_end));
                }
                for task in tasks.into_iter().rev() {
                    stack.push(task);
                }
            }
        }
    }
    changes
}
/// Count the lines before `prefix_end` and after `suffix_start` while scanning
/// only the two smallest of the prefix / middle / suffix byte regions.
fn prefix_and_suffix_line_counts(
    bytes: &[u8],
    prefix_end: usize,
    suffix_start: usize,
    total_lines: usize,
) -> (usize, usize) {
    let prefix_end = prefix_end.min(bytes.len());
    let suffix_start = suffix_start.max(prefix_end).min(bytes.len());
    let regions = [
        (prefix_end, 0usize),
        (suffix_start - prefix_end, 1usize),
        (bytes.len() - suffix_start, 2usize),
    ];
    let mut order = [0usize, 1, 2];
    order.sort_unstable_by_key(|&index| regions[index].0);
    let mut counts = [0usize; 3];
    let starts = [0usize, prefix_end, suffix_start];
    for &index in &order[..2] {
        let start = starts[index];
        let end = start + regions[index].0;
        counts[index] = count_lines(&bytes[start..end]);
    }
    let counted = counts[0] + counts[1] + counts[2];
    debug_assert!(counted <= total_lines);
    let largest = order[2];
    counts[largest] = total_lines.saturating_sub(counted);
    (counts[0], counts[2])
}

fn byte_difference_ratio_from_range(left: &str, right: &str, prefix: usize, common: usize) -> f64 {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    if left_bytes.is_empty() && right_bytes.is_empty() {
        return 0.0;
    }
    if left_bytes.is_empty() || right_bytes.is_empty() {
        return 1.0;
    }
    let common = common.min(left_bytes.len()).min(right_bytes.len());
    let prefix = prefix.min(common);
    let mut changed = left_bytes.len().abs_diff(right_bytes.len()) as u64;
    let left_rest = &left_bytes[prefix..common];
    let right_rest = &right_bytes[prefix..common];
    let mut index = 0usize;
    while index + 8 <= left_rest.len() {
        let a = u64::from_ne_bytes([
            left_rest[index],
            left_rest[index + 1],
            left_rest[index + 2],
            left_rest[index + 3],
            left_rest[index + 4],
            left_rest[index + 5],
            left_rest[index + 6],
            left_rest[index + 7],
        ]);
        let b = u64::from_ne_bytes([
            right_rest[index],
            right_rest[index + 1],
            right_rest[index + 2],
            right_rest[index + 3],
            right_rest[index + 4],
            right_rest[index + 5],
            right_rest[index + 6],
            right_rest[index + 7],
        ]);
        if a != b {
            changed += (a ^ b)
                .to_ne_bytes()
                .iter()
                .filter(|byte| **byte != 0)
                .count() as u64;
        }
        index += 8;
    }
    while index < left_rest.len() {
        if left_rest[index] != right_rest[index] {
            changed += 1;
        }
        index += 1;
    }
    let left_len = left_bytes.len() as f64;
    let right_len = right_bytes.len() as f64;
    let changed = changed as f64;
    ((changed / left_len + changed / right_len) / 2.0).clamp(0.0, 1.0)
}

/// Fast path for the common text comparison. It locates the common byte
/// prefix/suffix with chunked comparisons, aligns them to exact line
/// boundaries for LF/CRLF/CR input, materialises only the changed middle lines
/// (plus context), and never builds full-file line indexes or decoded string
/// copies.
fn compare_text_impl_fast(left: &str, right: &str, context: usize, max_hunks: usize) -> TextDiff {
    let lb = left.as_bytes();
    let rb = right.as_bytes();
    let total_left_lines = count_lines(lb);
    let total_right_lines = count_lines(rb);

    let prefix = common_prefix_bytes(lb, rb);
    let prefix_end = if prefix == 0 {
        0
    } else if is_line_boundary(lb, prefix) && is_line_boundary(rb, prefix) {
        prefix
    } else {
        line_start_before_index(lb, prefix.saturating_sub(1))
    };

    // Limit suffix matching to bytes after the common prefix so the two equal
    // regions can never overlap.
    let suffix = common_suffix_bytes(&lb[prefix..], &rb[prefix..]);
    let left_suffix_byte_start = lb.len() - suffix;
    let right_suffix_byte_start = rb.len() - suffix;
    let mut suffix_offset = 0usize;
    if suffix > 0 {
        loop {
            let left_position = left_suffix_byte_start + suffix_offset;
            let right_position = right_suffix_byte_start + suffix_offset;
            if is_line_start(lb, left_position) && is_line_start(rb, right_position) {
                break;
            }
            if suffix_offset >= suffix {
                break;
            }
            let remaining =
                &lb[left_suffix_byte_start + suffix_offset..left_suffix_byte_start + suffix];
            let Some(position) = memchr::memchr2(b'\r', b'\n', remaining) else {
                suffix_offset = suffix;
                break;
            };
            let absolute = suffix_offset + position;
            let terminator = left_suffix_byte_start + absolute;
            let step = if lb[terminator] == b'\r'
                && absolute + 1 < suffix
                && lb[terminator + 1] == b'\n'
            {
                2
            } else {
                1
            };
            suffix_offset = absolute + step;
        }
    }
    let left_suffix_line_start = left_suffix_byte_start + suffix_offset;
    let right_suffix_line_start = right_suffix_byte_start + suffix_offset;
    let (prefix_lines, suffix_lines) = prefix_and_suffix_line_counts(
        lb,
        prefix_end.min(left_suffix_line_start),
        left_suffix_line_start,
        total_left_lines,
    );

    let middle_start_line = prefix_lines.saturating_sub(context);
    let middle_start = if prefix_lines <= context {
        0
    } else {
        let mut start = prefix_end;
        for _ in 0..context {
            start = previous_line_start(lb, start);
        }
        start
    };
    let middle_end_for = |bytes: &[u8], suffix_start: usize| -> usize {
        if suffix_lines <= context {
            return bytes.len();
        }
        advance_lines(bytes, suffix_start, context)
    };
    let left_middle_end = middle_end_for(lb, left_suffix_line_start);
    let right_middle_end = middle_end_for(rb, right_suffix_line_start);
    let left_middle = &left[middle_start..left_middle_end];
    let right_middle = &right[middle_start..right_middle_end];
    let left_middle_lines = split_lines_inclusive(left_middle);
    let right_middle_lines = split_lines_inclusive(right_middle);

    let changes: Vec<LineChange> = if left_middle.len().saturating_add(right_middle.len())
        > 256 * 1024
    {
        fast_line_diff(&left_middle_lines, &right_middle_lines)
    } else {
        let mut changes = Vec::with_capacity(
            left_middle_lines
                .len()
                .saturating_add(right_middle_lines.len()),
        );
        let ops =
            similar::capture_diff_slices(Algorithm::Myers, &left_middle_lines, &right_middle_lines);
        append_line_diff_ops(&mut changes, ops, 0, 0);
        changes
    };
    let added_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Insert)
        .count();
    let removed_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Delete)
        .count();

    let mut hunks: Vec<TextHunk> = Vec::new();
    let mut truncated = false;
    let mut index = 0usize;
    let mut before_cursor = 0usize;
    let mut old_before = 0usize;
    let mut new_before = 0usize;
    while index < changes.len() {
        while index < changes.len() && changes[index].tag() == ChangeTag::Equal {
            index += 1;
        }
        if index >= changes.len() {
            break;
        }
        if hunks.len() >= max_hunks {
            truncated = true;
            break;
        }
        let first_change = index;
        let mut last_change = index;
        let mut probe = index + 1;
        while probe < changes.len() {
            if changes[probe].tag() != ChangeTag::Equal {
                last_change = probe;
                probe += 1;
                continue;
            }
            let run_start = probe;
            while probe < changes.len() && changes[probe].tag() == ChangeTag::Equal {
                probe += 1;
            }
            if probe >= changes.len() {
                break;
            }
            if probe - run_start <= context.saturating_mul(2) {
                last_change = probe;
                probe += 1;
            } else {
                break;
            }
        }

        let slice_start = first_change.saturating_sub(context);
        let slice_end = last_change
            .saturating_add(context)
            .min(changes.len().saturating_sub(1));
        while before_cursor < slice_start {
            let change = changes[before_cursor];
            if change.old_index().is_some() {
                old_before += 1;
            }
            if change.new_index().is_some() {
                new_before += 1;
            }
            before_cursor += 1;
        }
        let slice = &changes[slice_start..=slice_end];
        let old_start = slice
            .iter()
            .find_map(|change| change.old_index())
            .map(|index| index + middle_start_line + 1)
            .unwrap_or(middle_start_line + old_before);
        let new_start = slice
            .iter()
            .find_map(|change| change.new_index())
            .map(|index| index + middle_start_line + 1)
            .unwrap_or(middle_start_line + new_before);
        let old_len = slice
            .iter()
            .filter(|change| change.old_index().is_some())
            .count();
        let new_len = slice
            .iter()
            .filter(|change| change.new_index().is_some())
            .count();

        let lines = slice
            .iter()
            .map(|change| {
                let tag = match change.tag() {
                    ChangeTag::Equal => TextTag::Equal,
                    ChangeTag::Delete => TextTag::Delete,
                    ChangeTag::Insert => TextTag::Insert,
                };
                let (text, ending) = original_line(
                    change.tag(),
                    change.old_index(),
                    change.new_index(),
                    &left_middle_lines,
                    &right_middle_lines,
                );
                TextLine {
                    tag,
                    old_lineno: change
                        .old_index()
                        .map(|index| index + middle_start_line + 1),
                    new_lineno: change
                        .new_index()
                        .map(|index| index + middle_start_line + 1),
                    text,
                    ending,
                    spans: Vec::new(),
                }
            })
            .collect();

        hunks.push(TextHunk {
            old_start,
            old_len,
            new_start,
            new_len,
            lines,
        });
        index = last_change + 1;
    }

    annotate_word_changes(&mut hunks);

    TextDiff {
        format: String::new(),
        encoding_left: String::new(),
        encoding_right: String::new(),
        left_lines: total_left_lines,
        right_lines: total_right_lines,
        left_final_newline: left.is_empty() || left.ends_with(['\n', '\r']),
        right_final_newline: right.is_empty() || right.ends_with(['\n', '\r']),
        byte_difference_ratio: {
            let common_end = if lb.len() == rb.len() {
                lb.len().saturating_sub(suffix)
            } else {
                lb.len().min(rb.len())
            };
            byte_difference_ratio_from_range(left, right, prefix, common_end)
        },
        added_lines,
        removed_lines,
        hunks,
        truncated,
    }
}

fn compare_text_impl(
    diff_left: &str,
    diff_right: &str,
    original_left: &str,
    original_right: &str,
    context: usize,
    max_hunks: usize,
) -> TextDiff {
    if std::ptr::eq(diff_left, original_left) && std::ptr::eq(diff_right, original_right) {
        return compare_text_impl_fast(original_left, original_right, context, max_hunks);
    }
    let original_left_lines = split_lines_inclusive(original_left);
    let original_right_lines = split_lines_inclusive(original_right);

    // Most large files differ only near the beginning or end. Strip the
    // common line prefix/suffix before running Myers/patience, so the diff
    // works on the small changed middle instead of the whole file. Without
    // normalization the two inputs are the same allocation, so reuse the
    // already split original lines instead of allocating a second copy.
    let left_diff_owned;
    let left_diff_lines: &[&str] = if std::ptr::eq(diff_left, original_left) {
        &original_left_lines
    } else {
        left_diff_owned = split_lines_inclusive(diff_left);
        &left_diff_owned
    };
    let right_diff_owned;
    let right_diff_lines: &[&str] = if std::ptr::eq(diff_right, original_right) {
        &original_right_lines
    } else {
        right_diff_owned = split_lines_inclusive(diff_right);
        &right_diff_owned
    };
    let mut common_prefix = 0usize;
    while common_prefix < left_diff_lines.len()
        && common_prefix < right_diff_lines.len()
        && left_diff_lines[common_prefix] == right_diff_lines[common_prefix]
    {
        common_prefix += 1;
    }
    let mut common_suffix = 0usize;
    while common_suffix < left_diff_lines.len().saturating_sub(common_prefix)
        && common_suffix < right_diff_lines.len().saturating_sub(common_prefix)
        && left_diff_lines[left_diff_lines.len() - 1 - common_suffix]
            == right_diff_lines[right_diff_lines.len() - 1 - common_suffix]
    {
        common_suffix += 1;
    }
    let middle_start = common_prefix.saturating_sub(context);
    // `context` comes from the command line and may be arbitrarily large. Use
    // saturating arithmetic here: a plain `+` overflows for values close to
    // `usize::MAX`, which in release builds can wrap to a tiny range and make
    // two different files look equal.
    let left_end = left_diff_lines
        .len()
        .saturating_sub(common_suffix)
        .saturating_add(context)
        .min(left_diff_lines.len());
    let right_end = right_diff_lines
        .len()
        .saturating_sub(common_suffix)
        .saturating_add(context)
        .min(right_diff_lines.len());
    let left_middle = left_diff_lines[middle_start..left_end].concat();
    let right_middle = right_diff_lines[middle_start..right_end].concat();
    let diff = if left_middle.len().saturating_add(right_middle.len()) > 256 * 1024 {
        SimilarDiff::configure()
            .algorithm(Algorithm::Patience)
            .diff_lines(&left_middle, &right_middle)
    } else {
        SimilarDiff::from_lines(&left_middle, &right_middle)
    };
    let changes: Vec<_> = diff.iter_all_changes().collect();

    let added_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Insert)
        .count();
    let removed_lines = changes
        .iter()
        .filter(|change| change.tag() == ChangeTag::Delete)
        .count();

    let mut hunks: Vec<TextHunk> = Vec::new();
    let mut truncated = false;
    let mut index = 0usize;
    let mut before_cursor = 0usize;
    let mut old_before = 0usize;
    let mut new_before = 0usize;
    while index < changes.len() {
        while index < changes.len() && changes[index].tag() == ChangeTag::Equal {
            index += 1;
        }
        if index >= changes.len() {
            break;
        }
        if hunks.len() >= max_hunks {
            truncated = true;
            break;
        }
        let first_change = index;
        let mut last_change = index;
        let mut probe = index + 1;
        while probe < changes.len() {
            if changes[probe].tag() != ChangeTag::Equal {
                last_change = probe;
                probe += 1;
                continue;
            }
            let run_start = probe;
            while probe < changes.len() && changes[probe].tag() == ChangeTag::Equal {
                probe += 1;
            }
            if probe >= changes.len() {
                break;
            }
            // Keep nearby edits in one hunk when their context windows would
            // overlap, matching the previous range-merging behaviour.
            if probe - run_start <= context.saturating_mul(2) {
                last_change = probe;
                probe += 1;
            } else {
                break;
            }
        }

        let slice_start = first_change.saturating_sub(context);
        let slice_end = last_change
            .saturating_add(context)
            .min(changes.len().saturating_sub(1));
        // For a zero-length range (pure insertion/deletion) unified headers
        // point at the line *before* the edit. Advance the line counters once
        // per hunk instead of rescanning the full prefix for every hunk.
        while before_cursor < slice_start {
            let change = &changes[before_cursor];
            if change.old_index().is_some() {
                old_before += 1;
            }
            if change.new_index().is_some() {
                new_before += 1;
            }
            before_cursor += 1;
        }
        let slice = &changes[slice_start..=slice_end];
        let old_start = slice
            .iter()
            .find_map(|change| change.old_index())
            .map(|index| index + middle_start + 1)
            .unwrap_or(middle_start + old_before);
        let new_start = slice
            .iter()
            .find_map(|change| change.new_index())
            .map(|index| index + middle_start + 1)
            .unwrap_or(middle_start + new_before);
        let old_len = slice
            .iter()
            .filter(|change| change.old_index().is_some())
            .count();
        let new_len = slice
            .iter()
            .filter(|change| change.new_index().is_some())
            .count();

        let lines = slice
            .iter()
            .map(|change| {
                let tag = match change.tag() {
                    ChangeTag::Equal => TextTag::Equal,
                    ChangeTag::Delete => TextTag::Delete,
                    ChangeTag::Insert => TextTag::Insert,
                };
                let (text, ending) = original_line(
                    change.tag(),
                    change.old_index().map(|index| index + middle_start),
                    change.new_index().map(|index| index + middle_start),
                    &original_left_lines,
                    &original_right_lines,
                );
                TextLine {
                    tag,
                    old_lineno: change.old_index().map(|index| index + middle_start + 1),
                    new_lineno: change.new_index().map(|index| index + middle_start + 1),
                    text,
                    ending,
                    spans: Vec::new(),
                }
            })
            .collect();

        hunks.push(TextHunk {
            old_start,
            old_len,
            new_start,
            new_len,
            lines,
        });
        index = last_change + 1;
    }

    annotate_word_changes(&mut hunks);

    TextDiff {
        format: String::new(),
        encoding_left: String::new(),
        encoding_right: String::new(),
        left_lines: original_left_lines.len(),
        right_lines: original_right_lines.len(),
        left_final_newline: original_left.is_empty() || original_left.ends_with(['\n', '\r']),
        right_final_newline: original_right.is_empty() || original_right.ends_with(['\n', '\r']),
        byte_difference_ratio: byte_difference_ratio(original_left, original_right),
        added_lines,
        removed_lines,
        hunks,
        truncated,
    }
}

/// Pair consecutive deleted/inserted lines inside a hunk and mark the words
/// that actually changed. This mirrors the inline highlighting found in
/// difftastic and Open Diff without requiring a full syntax tree.
fn original_line(
    tag: ChangeTag,
    old_index: Option<usize>,
    new_index: Option<usize>,
    left_lines: &[&str],
    right_lines: &[&str],
) -> (String, LineEnding) {
    let (index, lines) = match tag {
        ChangeTag::Equal => (old_index.or(new_index), left_lines),
        ChangeTag::Delete => (old_index, left_lines),
        ChangeTag::Insert => (new_index, right_lines),
    };
    let Some(line) = index.and_then(|index| lines.get(index)) else {
        return (String::new(), LineEnding::NoNewline);
    };
    let (text, ending) = split_line_ending(line);
    (text.to_string(), ending)
}

const SIMILARITY_SCALE: u16 = 1000;
const MIN_LINE_SIMILARITY: u16 = 400;
const EMPTY_LINE_SIMILARITY: u16 = 500;
const MAX_FEATURE_CHARS: usize = 512;
const MAX_FEATURE_TOKENS: usize = 128;
const MAX_BLOCK_ALIGNMENT_CELLS: usize = 8_192;
const TOTAL_ALIGNMENT_CELL_BUDGET: usize = 32_768;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureCharClass {
    Lower,
    Upper,
    Digit,
    Caseless,
}

/// Bounded, deterministic feature set for one line. Tokens are lowercased
/// words split on whitespace, punctuation, underscores and camelCase
/// transitions, plus lowercased non-whitespace character bigrams. Both lists
/// are sorted and deduplicated so overlap counting is allocation-free during
/// alignment.
struct LineFeatures {
    tokens: Vec<String>,
    bigrams: Vec<u64>,
}

impl LineFeatures {
    fn from_line(line: &str) -> Self {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut previous_class = None;
        let mut token_limit_reached = false;
        let mut chars = line.chars().take(MAX_FEATURE_CHARS).peekable();
        while let Some(ch) = chars.next() {
            if ch.is_alphanumeric() {
                let class = if ch.is_uppercase() {
                    FeatureCharClass::Upper
                } else if ch.is_lowercase() {
                    FeatureCharClass::Lower
                } else if ch.is_numeric() {
                    FeatureCharClass::Digit
                } else {
                    FeatureCharClass::Caseless
                };
                let next_is_lower = chars.peek().is_some_and(|next| next.is_lowercase());
                let split = match (previous_class, class) {
                    (Some(FeatureCharClass::Lower), FeatureCharClass::Upper)
                    | (Some(FeatureCharClass::Digit), FeatureCharClass::Upper) => true,
                    (Some(FeatureCharClass::Upper), FeatureCharClass::Upper) => next_is_lower,
                    _ => false,
                };
                if split && !current.is_empty() {
                    push_feature_token(&mut tokens, &mut current);
                    if tokens.len() >= MAX_FEATURE_TOKENS {
                        token_limit_reached = true;
                        break;
                    }
                }
                for lower in ch.to_lowercase() {
                    current.push(lower);
                }
                previous_class = Some(class);
            } else if ch.is_whitespace() || ch == '_' {
                if !current.is_empty() {
                    push_feature_token(&mut tokens, &mut current);
                    if tokens.len() >= MAX_FEATURE_TOKENS {
                        token_limit_reached = true;
                        break;
                    }
                }
                previous_class = None;
            } else {
                if !current.is_empty() {
                    push_feature_token(&mut tokens, &mut current);
                    if tokens.len() >= MAX_FEATURE_TOKENS {
                        token_limit_reached = true;
                        break;
                    }
                }
                previous_class = None;
                let mut token = String::new();
                for lower in ch.to_lowercase() {
                    token.push(lower);
                }
                if !token.is_empty() {
                    tokens.push(token);
                    if tokens.len() >= MAX_FEATURE_TOKENS {
                        token_limit_reached = true;
                        break;
                    }
                }
            }
        }
        if !token_limit_reached && !current.is_empty() {
            push_feature_token(&mut tokens, &mut current);
        }
        tokens.sort();
        tokens.dedup();

        let mut bigrams = Vec::new();
        let mut previous = None;
        for ch in line.chars().take(MAX_FEATURE_CHARS) {
            if ch.is_whitespace() {
                continue;
            }
            for lower in ch.to_lowercase() {
                if let Some(prev) = previous {
                    bigrams.push(((prev as u64) << 32) | lower as u64);
                }
                previous = Some(lower);
            }
        }
        bigrams.sort_unstable();
        bigrams.dedup();
        Self { tokens, bigrams }
    }
}

fn push_feature_token(tokens: &mut Vec<String>, current: &mut String) {
    if current.is_empty() || tokens.len() >= MAX_FEATURE_TOKENS {
        current.clear();
        return;
    }
    tokens.push(std::mem::take(current));
}

fn sorted_dice<T: Ord>(left: &[T], right: &[T]) -> u16 {
    if left.is_empty() || right.is_empty() {
        return 0;
    }
    let mut left_index = 0usize;
    let mut right_index = 0usize;
    let mut common = 0u64;
    while left_index < left.len() && right_index < right.len() {
        match left[left_index].cmp(&right[right_index]) {
            std::cmp::Ordering::Less => left_index += 1,
            std::cmp::Ordering::Greater => right_index += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                left_index += 1;
                right_index += 1;
            }
        }
    }
    let total = (left.len() + right.len()) as u64;
    ((common * 2 * u64::from(SIMILARITY_SCALE)) / total) as u16
}

fn line_similarity(left: &LineFeatures, right: &LineFeatures) -> u16 {
    if left.tokens.is_empty()
        && left.bigrams.is_empty()
        && right.tokens.is_empty()
        && right.bigrams.is_empty()
    {
        // Both lines are empty or whitespace-only after normalization. Keep
        // them matchable, but give them less weight than real content lines so
        // a shifted blank line never steals an alignment from code lines.
        return EMPTY_LINE_SIMILARITY;
    }
    sorted_dice(&left.tokens, &right.tokens).max(sorted_dice(&left.bigrams, &right.bigrams))
}

/// Maximum-weight monotonic line matching restricted to pairs whose similarity
/// reaches `MIN_LINE_SIMILARITY`. Ties during traceback prefer a diagonal
/// match, then skipping the deleted line, then skipping the inserted line.
fn align_similar_lines(
    delete_count: usize,
    insert_count: usize,
    similarities: &[u16],
) -> Vec<(usize, usize)> {
    let width = insert_count + 1;
    let mut dp = vec![0u32; (delete_count + 1) * width];
    for delete_index in 1..=delete_count {
        for insert_index in 1..=insert_count {
            let skip_delete = dp[(delete_index - 1) * width + insert_index];
            let skip_insert = dp[delete_index * width + insert_index - 1];
            let mut best = skip_delete.max(skip_insert);
            let similarity = similarities[(delete_index - 1) * insert_count + (insert_index - 1)];
            if similarity >= MIN_LINE_SIMILARITY {
                let weight = u32::from(similarity - MIN_LINE_SIMILARITY + 1);
                let candidate =
                    dp[(delete_index - 1) * width + insert_index - 1].saturating_add(weight);
                if candidate > best {
                    best = candidate;
                }
            }
            dp[delete_index * width + insert_index] = best;
        }
    }

    let mut pairs = Vec::new();
    let mut delete_index = delete_count;
    let mut insert_index = insert_count;
    while delete_index > 0 && insert_index > 0 {
        let current = dp[delete_index * width + insert_index];
        let similarity = similarities[(delete_index - 1) * insert_count + (insert_index - 1)];
        let match_score = (similarity >= MIN_LINE_SIMILARITY).then(|| {
            let weight = u32::from(similarity - MIN_LINE_SIMILARITY + 1);
            dp[(delete_index - 1) * width + insert_index - 1] + weight
        });
        if match_score == Some(current) {
            pairs.push((delete_index - 1, insert_index - 1));
            delete_index -= 1;
            insert_index -= 1;
        } else if dp[(delete_index - 1) * width + insert_index] == current {
            delete_index -= 1;
        } else if dp[delete_index * width + insert_index - 1] == current {
            insert_index -= 1;
        } else {
            break;
        }
    }
    pairs.reverse();
    pairs
}

fn annotate_line_pair(deleted: &mut TextLine, inserted: &mut TextLine) {
    let (old_spans, new_spans) = word_spans(&deleted.text, &inserted.text);
    deleted.spans = old_spans;
    inserted.spans = new_spans;
}

fn annotate_positional_pairs(deleted: &mut [TextLine], inserted: &mut [TextLine]) {
    for (deleted_line, inserted_line) in deleted.iter_mut().zip(inserted.iter_mut()) {
        annotate_line_pair(deleted_line, inserted_line);
    }
}

fn annotate_line_block(
    deleted: &mut [TextLine],
    inserted: &mut [TextLine],
    remaining_alignment_cells: &mut usize,
) {
    let delete_count = deleted.len();
    let insert_count = inserted.len();
    if delete_count == 0 || insert_count == 0 {
        return;
    }
    for line in deleted.iter_mut().chain(inserted.iter_mut()) {
        line.spans.clear();
    }
    if delete_count == 1 && insert_count == 1 {
        // Preserve the exact single-line replacement highlighting behaviour.
        annotate_line_pair(&mut deleted[0], &mut inserted[0]);
        return;
    }
    let cells = delete_count.saturating_mul(insert_count);
    if cells > MAX_BLOCK_ALIGNMENT_CELLS || cells > *remaining_alignment_cells {
        // Bound quadratic work on hostile or huge replacement blocks. Falling
        // back to the historical positional pairing keeps the old behaviour.
        annotate_positional_pairs(deleted, inserted);
        return;
    }
    *remaining_alignment_cells -= cells;

    let deleted_features: Vec<LineFeatures> = deleted
        .iter()
        .map(|line| LineFeatures::from_line(&line.text))
        .collect();
    let inserted_features: Vec<LineFeatures> = inserted
        .iter()
        .map(|line| LineFeatures::from_line(&line.text))
        .collect();
    let mut similarities = vec![0u16; cells];
    for (delete_index, delete_features) in deleted_features.iter().enumerate() {
        let row = delete_index * insert_count;
        for (insert_index, insert_features) in inserted_features.iter().enumerate() {
            similarities[row + insert_index] = line_similarity(delete_features, insert_features);
        }
    }
    for (delete_index, insert_index) in
        align_similar_lines(delete_count, insert_count, &similarities)
    {
        annotate_line_pair(&mut deleted[delete_index], &mut inserted[insert_index]);
    }
}

fn annotate_word_changes(hunks: &mut [TextHunk]) {
    if hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>() > 4_000 {
        return;
    }
    let mut remaining_alignment_cells = TOTAL_ALIGNMENT_CELL_BUDGET;
    for hunk in hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].tag != TextTag::Delete {
                index += 1;
                continue;
            }
            let delete_start = index;
            while index < hunk.lines.len() && hunk.lines[index].tag == TextTag::Delete {
                index += 1;
            }
            let delete_end = index;
            let insert_start = index;
            while index < hunk.lines.len() && hunk.lines[index].tag == TextTag::Insert {
                index += 1;
            }
            let insert_end = index;
            if insert_start == insert_end {
                continue;
            }
            let (before_insert, from_insert) = hunk.lines.split_at_mut(insert_start);
            annotate_line_block(
                &mut before_insert[delete_start..delete_end],
                &mut from_insert[..insert_end - insert_start],
                &mut remaining_alignment_cells,
            );
        }
    }
}

fn word_spans(old: &str, new: &str) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    if old.len() > 4000 || new.len() > 4000 {
        return (Vec::new(), Vec::new());
    }
    let diff = SimilarDiff::from_words(old, new);
    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();
    for change in diff.iter_all_changes() {
        let text = change.value();
        if text.is_empty() {
            continue;
        }
        match change.tag() {
            ChangeTag::Equal => {
                old_spans.push(InlineSpan {
                    text: text.to_string(),
                    changed: false,
                });
                new_spans.push(InlineSpan {
                    text: text.to_string(),
                    changed: false,
                });
            }
            ChangeTag::Delete => old_spans.push(InlineSpan {
                text: text.to_string(),
                changed: true,
            }),
            ChangeTag::Insert => new_spans.push(InlineSpan {
                text: text.to_string(),
                changed: true,
            }),
        }
    }
    (old_spans, new_spans)
}

#[derive(Debug, Clone)]
pub struct DecodedText {
    pub text: String,
    pub encoding: String,
    pub lossy: bool,
}

impl DecodedText {
    /// Additive warning describing lossy decoding, suitable for report
    /// warnings. `None` means every input byte was decoded faithfully.
    pub fn lossy_warning(&self, side: &str) -> Option<String> {
        self.lossy.then(|| {
            format!(
                "{side}: {} decoding was lossy; invalid byte sequences were replaced and comparison may be incomplete",
                self.encoding
            )
        })
    }
}

/// Decode bytes and return the additive lossiness warning alongside the
/// decoded text. Existing callers can keep using [`decode_text`] unchanged.
pub fn decode_text_with_warning(bytes: &[u8], side: &str) -> (DecodedText, Option<String>) {
    let decoded = decode_text(bytes);
    let warning = decoded.lossy_warning(side);
    (decoded, warning)
}

/// Decode bytes using BOM detection, UTF-8, then statistical detection.
/// This is what lets Windows/GBK/UTF-16 files compare as text rather than
/// noise.
pub fn decode_text(bytes: &[u8]) -> DecodedText {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(rest, "UTF-8 (BOM)");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, lossy) = encoding_rs::UTF_16LE.decode_without_bom_handling(rest);
        return DecodedText {
            text: text.into_owned(),
            encoding: "UTF-16LE".to_string(),
            lossy,
        };
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, lossy) = encoding_rs::UTF_16BE.decode_without_bom_handling(rest);
        return DecodedText {
            text: text.into_owned(),
            encoding: "UTF-16BE".to_string(),
            lossy,
        };
    }
    if let Some(decoded) = decode_bomless_utf16(bytes) {
        return decoded;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return DecodedText {
            text: text.to_string(),
            encoding: "UTF-8".to_string(),
            lossy: false,
        };
    }

    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let encoding = detector.guess(None, true);
    let (text, lossy) = encoding.decode_without_bom_handling(bytes);
    DecodedText {
        text: text.into_owned(),
        encoding: encoding.name().to_string(),
        lossy,
    }
}

/// Detect ASCII-heavy UTF-16 files that lack a BOM. This must run before the
/// UTF-8 check because UTF-16 bytes for ASCII text (for example `h\0i\0`) are
/// themselves valid UTF-8 and would otherwise decode with embedded NULs.
fn decode_bomless_utf16(bytes: &[u8]) -> Option<DecodedText> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) || !bytes.contains(&0) {
        return None;
    }
    let units = bytes.len() / 2;
    let mut even_nuls = 0usize;
    let mut odd_nuls = 0usize;
    for pair in bytes.as_chunks::<2>().0 {
        if pair[0] == 0 {
            even_nuls += 1;
        }
        if pair[1] == 0 {
            odd_nuls += 1;
        }
    }
    // In UTF-16LE ASCII text the high byte (second byte) is NUL; in UTF-16BE
    // it is the first byte. Require a clear, asymmetric alternating-NUL
    // pattern so legacy single-byte text and binary noise are not misread.
    let (encoding, dominant, other) = if odd_nuls > even_nuls {
        (encoding_rs::UTF_16LE, odd_nuls, even_nuls)
    } else if even_nuls > odd_nuls {
        (encoding_rs::UTF_16BE, even_nuls, odd_nuls)
    } else {
        return None;
    };
    if dominant < units.div_ceil(4) || dominant < other.saturating_mul(4) {
        return None;
    }
    let (text, had_errors) = encoding.decode_without_bom_handling(bytes);
    if had_errors
        || text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(DecodedText {
        text: text.into_owned(),
        encoding: encoding.name().to_string(),
        lossy: false,
    })
}

fn decode_utf8(bytes: &[u8], label: &str) -> DecodedText {
    match std::str::from_utf8(bytes) {
        Ok(text) => DecodedText {
            text: text.to_string(),
            encoding: label.to_string(),
            lossy: false,
        },
        Err(_) => DecodedText {
            text: String::from_utf8_lossy(bytes).into_owned(),
            encoding: label.to_string(),
            lossy: true,
        },
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/text.rs"]
mod tests;
