use crate::MiddleOp;
use std::cell::RefCell;

const NEG: isize = isize::MIN / 4;

pub(crate) enum MyersOutcome {
    Diff(Vec<MiddleOp>),
    DistanceExceeded,
    WorkExceeded,
}

pub(crate) trait MyersSymbol: Eq + Sized {
    fn extend_snake(
        old: &[Self],
        new: &[Self],
        x: usize,
        y: usize,
        work: &mut usize,
        budget: Option<usize>,
    ) -> Option<usize>;

    /// Cheap aligned edit script cost (delete/insert every mismatching byte),
    /// or `None` when no tightening below `cap` is available.
    fn aligned_upper_bound(old: &[Self], new: &[Self], cap: usize) -> Option<usize>;
}

#[inline(always)]
fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    let mut buffer = [0u8; 8];
    buffer.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(buffer)
}

impl MyersSymbol for u8 {
    #[inline(always)]
    fn extend_snake(
        old: &[Self],
        new: &[Self],
        x: usize,
        y: usize,
        work: &mut usize,
        budget: Option<usize>,
    ) -> Option<usize> {
        if !charge(work, budget) {
            return None;
        }
        if old[x] != new[y] {
            return Some(x);
        }
        let max = (old.len() - x).min(new.len() - y);
        let mut matched = 1usize;
        while matched + 8 <= max {
            if !charge(work, budget) {
                return None;
            }
            let difference = read_u64_le(old, x + matched) ^ read_u64_le(new, y + matched);
            if difference != 0 {
                return Some(x + matched + (difference.trailing_zeros() >> 3) as usize);
            }
            matched += 8;
        }
        while matched < max {
            if !charge(work, budget) {
                return None;
            }
            if old[x + matched] != new[y + matched] {
                break;
            }
            matched += 1;
        }
        Some(x + matched)
    }

    fn aligned_upper_bound(old: &[Self], new: &[Self], cap: usize) -> Option<usize> {
        if old.len() != new.len() || cap == 0 {
            return None;
        }
        let max_mismatches = cap.saturating_sub(1) / 2;
        let mut mismatches = 0usize;
        let len = old.len();
        let mut index = 0usize;
        while index + 32 <= len {
            let d0 = read_u64_le(old, index) ^ read_u64_le(new, index);
            let d1 = read_u64_le(old, index + 8) ^ read_u64_le(new, index + 8);
            let d2 = read_u64_le(old, index + 16) ^ read_u64_le(new, index + 16);
            let d3 = read_u64_le(old, index + 24) ^ read_u64_le(new, index + 24);
            if d0 | d1 | d2 | d3 != 0 {
                for difference in [d0, d1, d2, d3] {
                    for byte in difference.to_le_bytes() {
                        if byte != 0 {
                            mismatches += 1;
                            if mismatches > max_mismatches {
                                return None;
                            }
                        }
                    }
                }
            }
            index += 32;
        }
        while index + 8 <= len {
            let difference = read_u64_le(old, index) ^ read_u64_le(new, index);
            if difference != 0 {
                for byte in difference.to_le_bytes() {
                    if byte != 0 {
                        mismatches += 1;
                        if mismatches > max_mismatches {
                            return None;
                        }
                    }
                }
            }
            index += 8;
        }
        while index < len {
            if old[index] != new[index] {
                mismatches += 1;
                if mismatches > max_mismatches {
                    return None;
                }
            }
            index += 1;
        }
        (mismatches * 2 < cap).then_some(mismatches * 2)
    }
}

impl MyersSymbol for u64 {
    #[inline(always)]
    fn extend_snake(
        old: &[Self],
        new: &[Self],
        x: usize,
        y: usize,
        work: &mut usize,
        budget: Option<usize>,
    ) -> Option<usize> {
        let max = (old.len() - x).min(new.len() - y);
        let mut matched = 0usize;
        while matched < max {
            if !charge(work, budget) {
                return None;
            }
            if old[x + matched] != new[y + matched] {
                break;
            }
            matched += 1;
        }
        Some(x + matched)
    }

    fn aligned_upper_bound(old: &[Self], new: &[Self], cap: usize) -> Option<usize> {
        if old.len() != new.len() || cap == 0 {
            return None;
        }
        let max_mismatches = cap.saturating_sub(1) / 2;
        let mut mismatches = 0usize;
        for index in 0..old.len() {
            if old[index] != new[index] {
                mismatches += 1;
                if mismatches > max_mismatches {
                    return None;
                }
            }
        }
        (mismatches * 2 < cap).then_some(mismatches * 2)
    }
}

#[inline(always)]
fn snake_after_first(old: &[u8], new: &[u8], x: usize, y: usize) -> usize {
    let max = (old.len() - x).min(new.len() - y);
    let mut matched = 1usize;
    while matched + 8 <= max {
        let difference = read_u64_le(old, x + matched) ^ read_u64_le(new, y + matched);
        if difference != 0 {
            return matched + (difference.trailing_zeros() >> 3) as usize;
        }
        matched += 8;
    }
    while matched < max && old[x + matched] == new[y + matched] {
        matched += 1;
    }
    matched
}

#[inline]
pub(crate) fn aligned_upper_bound_bytes(old: &[u8], new: &[u8], cap: usize) -> Option<usize> {
    u8::aligned_upper_bound(old, new, cap)
}

/// Fast byte-only Myers path using compact contiguous parity arrays and
/// 32-bit trace storage. Falls back to the generic implementation for slices
/// larger than `i32`.
pub(crate) fn myers_diff_bytes_with_upper(
    old: &[u8],
    new: &[u8],
    max_distance: usize,
    precomputed_upper: Option<Option<usize>>,
) -> Option<Vec<MiddleOp>> {
    let base_limit = max_distance.min(old.len().saturating_add(new.len()));
    if old.len() > i32::MAX as usize
        || new.len() > i32::MAX as usize
        || base_limit > i32::MAX as usize
    {
        return myers_diff(old, new, max_distance);
    }
    match myers_diff_bytes_inner(old, new, max_distance, precomputed_upper) {
        MyersOutcome::Diff(ops) => Some(ops),
        MyersOutcome::DistanceExceeded | MyersOutcome::WorkExceeded => None,
    }
}

const NEG32: i32 = i32::MIN / 4;

#[derive(Default)]
struct MyersWorkspace {
    prev: Vec<i32>,
    curr: Vec<i32>,
    trace: Vec<i32>,
    rows: Vec<TraceRow>,
}

thread_local! {
    static MYERS_WORKSPACE: RefCell<MyersWorkspace> = RefCell::new(MyersWorkspace::default());
}

fn myers_diff_bytes_inner(
    old: &[u8],
    new: &[u8],
    max_distance: usize,
    precomputed_upper: Option<Option<usize>>,
) -> MyersOutcome {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return MyersOutcome::Diff(if m == 0 {
            Vec::new()
        } else {
            vec![MiddleOp::Insert {
                new_start: 0,
                len: m,
            }]
        });
    }
    if m == 0 {
        return MyersOutcome::Diff(vec![MiddleOp::Delete {
            old_start: 0,
            len: n,
        }]);
    }
    let base_limit = max_distance.min(n.saturating_add(m));
    let mut limit = base_limit;
    let upper = match precomputed_upper {
        Some(upper) => upper,
        None => u8::aligned_upper_bound(old, new, base_limit),
    };
    if let Some(upper) = upper
        && upper < limit
    {
        limit = upper;
    }
    const PAD: usize = 8;
    let n32 = n as i32;
    let m32 = m as i32;
    let limit32 = limit as i32;
    let target = n32 - m32;
    if target.abs() > limit32 {
        return MyersOutcome::DistanceExceeded;
    }
    let buffer_len = limit + 1 + 2 * PAD;
    let trace_capacity = if (256..=2048).contains(&limit) {
        let side = limit + 1;
        side.saturating_mul(side) / 4 + side + 16
    } else {
        0
    };
    MYERS_WORKSPACE.with(|cell| {
        let mut workspace = cell.borrow_mut();
        let MyersWorkspace {
            prev: prev_buf,
            curr: curr_buf,
            trace,
            rows: trace_rows,
        } = &mut *workspace;
        prev_buf.clear();
        prev_buf.resize(buffer_len, NEG32);
        curr_buf.clear();
        curr_buf.resize(buffer_len, NEG32);
        trace.clear();
        if trace.capacity() < trace_capacity {
            trace.reserve(trace_capacity);
        }
        trace_rows.clear();
        if trace_rows.capacity() < limit + 1 {
            trace_rows.reserve(limit + 1);
        }
        trace_rows.push(TraceRow {
            start: 0,
            lo: 1,
            hi: 0,
        });
        let mut found_d = None;

        // Layer 0: only diagonal 0 is reachable.
        let mut x0 = 0i32;
        let mut y0 = 0i32;
        if old[0] == new[0] {
            let matched0 = snake_after_first(old, new, 0, 0);
            x0 += matched0 as i32;
            y0 += matched0 as i32;
        }
        curr_buf[PAD] = x0;
        if x0 >= n32 && y0 >= m32 {
            found_d = Some(0);
        }
        std::mem::swap(prev_buf, curr_buf);
        let mut prev_len = 1usize;
        let mut prev_lo = 0i32;
        let mut prev_hi = 0i32;

        if found_d.is_none() {
            for d in 1..=limit {
                let d_i = d as i32;
                let rem = limit32 - d_i;
                let mut lo = (-d_i).max(target - rem);
                let mut hi = d_i.min(target + rem);
                if (lo + d_i) & 1 != 0 {
                    lo += 1;
                }
                if (hi + d_i) & 1 != 0 {
                    hi -= 1;
                }
                if lo > hi {
                    break;
                }

                // Record the previous layer compactly for backtracking.
                let start = trace.len();
                trace.extend_from_slice(&prev_buf[PAD..PAD + prev_len]);
                trace_rows.push(TraceRow {
                    start,
                    lo: prev_lo as isize,
                    hi: prev_hi as isize,
                });

                let cur_len = ((hi - lo) / 2 + 1) as usize;
                for slot in &mut curr_buf[PAD - 4..PAD] {
                    *slot = NEG32;
                }
                for slot in &mut curr_buf[PAD + cur_len..PAD + cur_len + 4] {
                    *slot = NEG32;
                }
                let base_offset = (PAD as isize + ((lo - 1 - prev_lo) as isize) / 2) as usize;
                let left_slice = &prev_buf[base_offset..base_offset + cur_len];
                let right_slice = &prev_buf[base_offset + 1..base_offset + 1 + cur_len];
                let curr_range = &mut curr_buf[PAD..PAD + cur_len];
                let mut k = lo;
                let mut reached = false;
                for (slot, (&left, &right)) in curr_range
                    .iter_mut()
                    .zip(left_slice.iter().zip(right_slice.iter()))
                {
                    let mut x = left.wrapping_add(1).max(right);
                    let y = x - k;
                    let xu = x as usize;
                    let yu = y as usize;
                    if xu < old.len() && yu < new.len() && old[xu] == new[yu] {
                        x += snake_after_first(old, new, xu, yu) as i32;
                    }
                    let y = x - k;
                    *slot = x;
                    reached |= x >= n32 && y >= m32;
                    k += 2;
                }
                if reached {
                    found_d = Some(d);
                    break;
                }
                std::mem::swap(prev_buf, curr_buf);
                prev_len = cur_len;
                prev_lo = lo;
                prev_hi = hi;
            }
        }

        let Some(found_d) = found_d else {
            return MyersOutcome::DistanceExceeded;
        };
        let mut rev: Vec<MiddleOp> = Vec::with_capacity(found_d * 2 + 1);
        let mut x = n32;
        let mut y = m32;
        for d in (1..=found_d).rev() {
            let row = trace_rows[d];
            let previous_v = |diagonal: i32| -> i32 {
                let diag = diagonal as isize;
                if diag < row.lo || diag > row.hi {
                    NEG32
                } else {
                    trace[row.start + ((diag - row.lo) / 2) as usize]
                }
            };
            let d_i = d as i32;
            let k = x - y;
            let previous_k = if k == -d_i || (k != d_i && previous_v(k - 1) < previous_v(k + 1)) {
                k + 1
            } else {
                k - 1
            };
            let previous_x = previous_v(previous_k);
            let previous_y = previous_x - previous_k;
            let (start_x, start_y, edit_op) = if previous_k == k - 1 {
                (
                    previous_x + 1,
                    previous_y,
                    MiddleOp::Delete {
                        old_start: previous_x.max(0) as usize,
                        len: 1,
                    },
                )
            } else {
                (
                    previous_x,
                    previous_y + 1,
                    MiddleOp::Insert {
                        new_start: previous_y.max(0) as usize,
                        len: 1,
                    },
                )
            };
            let snake_len = x - start_x;
            if snake_len > 0 {
                debug_assert_eq!(y - start_y, snake_len);
                rev.push(MiddleOp::Equal {
                    old_start: start_x.max(0) as usize,
                    new_start: start_y.max(0) as usize,
                    len: snake_len as usize,
                });
            }
            rev.push(edit_op);
            x = previous_x;
            y = previous_y;
        }
        if x > 0 {
            debug_assert_eq!(x, y);
            rev.push(MiddleOp::Equal {
                old_start: 0,
                new_start: 0,
                len: x as usize,
            });
        }
        rev.reverse();
        let mut write = 0usize;
        for read in 0..rev.len() {
            let op = rev[read];
            if write > 0 {
                let merged = match (&mut rev[write - 1], op) {
                    (
                        MiddleOp::Equal {
                            old_start,
                            new_start,
                            len,
                        },
                        MiddleOp::Equal {
                            old_start: next_old,
                            new_start: next_new,
                            len: next_len,
                        },
                    ) if *old_start + *len == next_old && *new_start + *len == next_new => {
                        *len += next_len;
                        true
                    }
                    (
                        MiddleOp::Delete { old_start, len },
                        MiddleOp::Delete {
                            old_start: next_old,
                            len: next_len,
                        },
                    ) if *old_start + *len == next_old => {
                        *len += next_len;
                        true
                    }
                    (
                        MiddleOp::Insert { new_start, len },
                        MiddleOp::Insert {
                            new_start: next_new,
                            len: next_len,
                        },
                    ) if *new_start + *len == next_new => {
                        *len += next_len;
                        true
                    }
                    _ => false,
                };
                if merged {
                    continue;
                }
            }
            rev[write] = op;
            write += 1;
        }
        rev.truncate(write);
        MyersOutcome::Diff(rev)
    })
}

/// Bounded Myers diff over the changed middle slices.
///
/// Returns `None` when the minimal edit distance exceeds `max_distance`.
#[inline(never)]
pub(crate) fn myers_diff<T: MyersSymbol>(
    old: &[T],
    new: &[T],
    max_distance: usize,
) -> Option<Vec<MiddleOp>> {
    match myers_diff_limited(old, new, max_distance, None) {
        MyersOutcome::Diff(ops) => Some(ops),
        MyersOutcome::DistanceExceeded | MyersOutcome::WorkExceeded => None,
    }
}

#[inline]
fn charge(work: &mut usize, budget: Option<usize>) -> bool {
    if let Some(budget) = budget {
        if *work >= budget {
            return false;
        }
        *work += 1;
    }
    true
}

#[derive(Debug, Clone, Copy)]
struct TraceRow {
    start: usize,
    lo: isize,
    hi: isize,
}

/// Bounded Myers with an optional operation budget so callers can abandon an
/// expensive exact search and switch to the small-file engine.
pub(crate) fn myers_diff_limited<T: MyersSymbol>(
    old: &[T],
    new: &[T],
    max_distance: usize,
    work_budget: Option<usize>,
) -> MyersOutcome {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return MyersOutcome::Diff(if m == 0 {
            Vec::new()
        } else {
            vec![MiddleOp::Insert {
                new_start: 0,
                len: m,
            }]
        });
    }
    if m == 0 {
        return MyersOutcome::Diff(vec![MiddleOp::Delete {
            old_start: 0,
            len: n,
        }]);
    }

    let base_limit = max_distance.min(n.saturating_add(m));
    let mut limit = base_limit;
    if base_limit >= 2
        && let Some(upper) = T::aligned_upper_bound(old, new, base_limit)
        && upper < limit
    {
        limit = upper;
    }
    if limit > (isize::MAX as usize - 16) / 2 {
        return MyersOutcome::WorkExceeded;
    }
    const PADDING: isize = 8;
    let offset = limit as isize + PADDING;
    let size = 2 * limit + 1 + 2 * PADDING as usize;
    let mut v = vec![NEG; size];
    let trace_capacity = if (256..=2048).contains(&limit) {
        let side = limit + 1;
        side.saturating_mul(side) / 4 + side + 16
    } else {
        0
    };
    let mut trace: Vec<isize> = Vec::with_capacity(trace_capacity);
    let mut trace_rows: Vec<TraceRow> = Vec::with_capacity(limit + 1);
    trace_rows.push(TraceRow {
        start: 0,
        lo: 1,
        hi: 0,
    });
    let target = n as isize - m as isize;
    let max_d = limit as isize;
    let mut prev_lo = 0isize;
    let mut prev_hi = -1isize;
    let mut found_d = None;
    let mut work = 0usize;

    for d in 0..=limit {
        let d_i = d as isize;
        let rem = max_d - d_i;
        let mut lo = (-d_i).max(target - rem);
        let mut hi = d_i.min(target + rem);
        // Only diagonals with the same parity as `d` are visited.
        if (lo + d_i) & 1 != 0 {
            lo += 1;
        }
        if (hi + d_i) & 1 != 0 {
            hi -= 1;
        }
        if lo > hi {
            break;
        }
        if d > 0 {
            let start = trace.len();
            let mut k = prev_lo;
            while k <= prev_hi {
                trace.push(v[(offset + k) as usize]);
                k += 2;
            }
            trace_rows.push(TraceRow {
                start,
                lo: prev_lo,
                hi: prev_hi,
            });
            for delta in [2isize, 4, 6] {
                for diagonal in [prev_lo - delta, prev_hi + delta] {
                    let index = (diagonal + offset) as usize;
                    v[index] = NEG;
                }
            }
        }

        let mut k = lo;
        let mut index = (lo + offset) as usize;
        while k <= hi {
            if !charge(&mut work, work_budget) {
                return MyersOutcome::WorkExceeded;
            }
            let mut x = if d == 0 {
                0
            } else {
                let left = v[index - 1].wrapping_add(1);
                let right = v[index + 1];
                left.max(right)
            };
            let mut y = x - k;
            let x_usize = x as usize;
            let y_usize = y as usize;
            if x_usize < n && y_usize < m {
                let Some(new_x) =
                    T::extend_snake(old, new, x_usize, y_usize, &mut work, work_budget)
                else {
                    return MyersOutcome::WorkExceeded;
                };
                let advanced = (new_x - x_usize) as isize;
                x += advanced;
                y += advanced;
            }
            v[index] = x;
            if x >= n as isize && y >= m as isize {
                found_d = Some(d);
                break;
            }
            k += 2;
            index += 2;
        }
        if found_d.is_some() {
            break;
        }
        prev_lo = lo;
        prev_hi = hi;
    }

    let Some(found_d) = found_d else {
        return MyersOutcome::DistanceExceeded;
    };
    let mut rev: Vec<MiddleOp> = Vec::with_capacity(found_d * 2 + 1);
    let mut x = n as isize;
    let mut y = m as isize;

    for d in (1..=found_d).rev() {
        let row = trace_rows[d];
        let previous_v = |diagonal: isize| -> isize {
            if diagonal < row.lo || diagonal > row.hi {
                NEG
            } else {
                trace[row.start + ((diagonal - row.lo) / 2) as usize]
            }
        };
        let d_i = d as isize;
        let k = x - y;
        let previous_k = if k == -d_i || (k != d_i && previous_v(k - 1) < previous_v(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = previous_v(previous_k);
        let previous_y = previous_x - previous_k;

        let (start_x, start_y, edit_op) = if previous_k == k - 1 {
            (
                previous_x + 1,
                previous_y,
                MiddleOp::Delete {
                    old_start: previous_x.max(0) as usize,
                    len: 1,
                },
            )
        } else {
            (
                previous_x,
                previous_y + 1,
                MiddleOp::Insert {
                    new_start: previous_y.max(0) as usize,
                    len: 1,
                },
            )
        };

        let snake_len = x - start_x;
        if snake_len > 0 {
            debug_assert_eq!(y - start_y, snake_len);
            rev.push(MiddleOp::Equal {
                old_start: start_x.max(0) as usize,
                new_start: start_y.max(0) as usize,
                len: snake_len as usize,
            });
        }
        rev.push(edit_op);
        x = previous_x;
        y = previous_y;
    }
    if x > 0 {
        debug_assert_eq!(x, y);
        rev.push(MiddleOp::Equal {
            old_start: 0,
            new_start: 0,
            len: x as usize,
        });
    }

    rev.reverse();
    let mut write = 0usize;
    for read in 0..rev.len() {
        let op = rev[read];
        if write > 0 {
            let merged = match (&mut rev[write - 1], op) {
                (
                    MiddleOp::Equal {
                        old_start,
                        new_start,
                        len,
                    },
                    MiddleOp::Equal {
                        old_start: next_old,
                        new_start: next_new,
                        len: next_len,
                    },
                ) if *old_start + *len == next_old && *new_start + *len == next_new => {
                    *len += next_len;
                    true
                }
                (
                    MiddleOp::Delete { old_start, len },
                    MiddleOp::Delete {
                        old_start: next_old,
                        len: next_len,
                    },
                ) if *old_start + *len == next_old => {
                    *len += next_len;
                    true
                }
                (
                    MiddleOp::Insert { new_start, len },
                    MiddleOp::Insert {
                        new_start: next_new,
                        len: next_len,
                    },
                ) if *new_start + *len == next_new => {
                    *len += next_len;
                    true
                }
                _ => false,
            };
            if merged {
                continue;
            }
        }
        rev[write] = op;
        write += 1;
    }
    rev.truncate(write);
    MyersOutcome::Diff(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    #[test]
    fn byte_fast_matches_generic_implementation() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let cases: &[(&[u8], &[u8])] = &[
            (b"", b""),
            (b"a", b"b"),
            (b"ab", b"ba"),
            (b"abc", b"axc"),
            (b"aaaaa", b"aaa"),
            (b"ababab", b"bababa"),
        ];
        for &(old, new) in cases {
            for cap in [0usize, 1, 2, 3, 4, 8, 64] {
                assert_eq!(
                    myers_diff_bytes_with_upper(old, new, cap, None),
                    myers_diff::<u8>(old, new, cap),
                    "old={old:?} new={new:?} cap={cap}"
                );
            }
        }
        for case in 0..600 {
            let old_len = (rng.next() % 48) as usize;
            let new_len = (rng.next() % 48) as usize;
            let alphabet = if case % 3 == 0 { 2u8 } else { 6u8 };
            let old: Vec<u8> = (0..old_len)
                .map(|_| (rng.next() % u64::from(alphabet)) as u8)
                .collect();
            let new: Vec<u8> = (0..new_len)
                .map(|_| (rng.next() % u64::from(alphabet)) as u8)
                .collect();
            for cap in [2usize, 4, 16, 64] {
                assert_eq!(
                    myers_diff_bytes_with_upper(&old, &new, cap, None),
                    myers_diff::<u8>(&old, &new, cap),
                    "old={old:?} new={new:?} cap={cap}"
                );
            }
        }
        let old: Vec<u8> = (0..4096).map(|_| (rng.next() >> 24) as u8).collect();
        let mut new = old.clone();
        for index in (0..4096).step_by(257) {
            new[index] ^= 0x5a;
        }
        assert_eq!(
            myers_diff_bytes_with_upper(&old, &new, 10_000, None),
            myers_diff::<u8>(&old, &new, 10_000)
        );
    }

    #[test]
    fn byte_fast_matches_generic_on_varied_shapes_and_caps() {
        let mut rng = Rng(0xd1b5_4a32_d192_ed03);
        for case in 0..240 {
            let old_len = (rng.next() % 320) as usize;
            let new_len = (rng.next() % 320) as usize;
            let alphabet = 1 + (case % 8) as u8;
            let old: Vec<u8> = (0..old_len)
                .map(|_| (rng.next() % u64::from(alphabet)) as u8)
                .collect();
            let new: Vec<u8> = (0..new_len)
                .map(|_| (rng.next() % u64::from(alphabet)) as u8)
                .collect();
            for cap in [0usize, 1, 2, 3, 5, 9, 17, 33, 65, 129, usize::MAX] {
                assert_eq!(
                    myers_diff_bytes_with_upper(&old, &new, cap, None),
                    myers_diff::<u8>(&old, &new, cap),
                    "case={case} old={old:?} new={new:?} cap={cap}"
                );
                assert_eq!(
                    myers_diff_bytes_with_upper(&old, &new, cap, Some(None)),
                    myers_diff::<u8>(&old, &new, cap),
                    "case={case} precomputed old={old:?} new={new:?} cap={cap}"
                );
            }
        }
        for case in 0..24 {
            let old_len = 1024 + (rng.next() % 4096) as usize;
            let new_len = 1024 + (rng.next() % 4096) as usize;
            let old: Vec<u8> = (0..old_len).map(|_| (rng.next() >> 24) as u8).collect();
            let mut new = old[..new_len.min(old.len())].to_vec();
            if new_len > old.len() {
                new.extend((0..new_len - old.len()).map(|_| (rng.next() >> 24) as u8));
            }
            for _ in 0..(case % 5) {
                if !new.is_empty() {
                    let index = (rng.next() as usize) % new.len();
                    new[index] ^= 0x5a;
                }
            }
            for cap in [8usize, 64, 512] {
                assert_eq!(
                    myers_diff_bytes_with_upper(&old, &new, cap, None),
                    myers_diff::<u8>(&old, &new, cap),
                    "large case={case} cap={cap}"
                );
            }
        }
    }
}
