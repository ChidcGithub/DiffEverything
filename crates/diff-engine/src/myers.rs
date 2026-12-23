use crate::MiddleOp;

pub(crate) enum MyersOutcome {
    Diff(Vec<MiddleOp>),
    DistanceExceeded,
    WorkExceeded,
}

/// Bounded Myers diff over the changed middle slices.
///
/// Returns `None` when the minimal edit distance exceeds `max_distance`.
pub(crate) fn myers_diff<T: Eq>(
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

/// Bounded Myers with an optional operation budget so callers can abandon an
/// expensive exact search and switch to the small-file engine.
pub(crate) fn myers_diff_limited<T: Eq>(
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

    let limit = max_distance.min(n + m);
    let offset = limit as isize + 1;
    let size = 2 * limit + 3;
    let mut v = vec![0isize; size];
    // Compact trace: row `d` stores the V values for diagonals `-d..=d`
    // before layer `d` runs. Row `d` starts at `d * d`, so the trace grows as
    // `(D + 1)^2` instead of `max_distance * D`.
    let mut trace: Vec<isize> = Vec::new();
    let mut found_d = None;
    let mut work = 0usize;

    'search: for d in 0..=limit {
        let d_i = d as isize;
        let row_start = (offset - d_i) as usize;
        let row_end = (offset + d_i) as usize + 1;
        trace.extend_from_slice(&v[row_start..row_end]);

        let mut k = -d_i;
        while k <= d_i {
            if !charge(&mut work, work_budget) {
                return MyersOutcome::WorkExceeded;
            }
            let index = (k + offset) as usize;
            let mut x = if k == -d_i || (k != d_i && v[index - 1] < v[index + 1]) {
                v[index + 1]
            } else {
                v[index - 1] + 1
            };
            let mut y = x - k;
            while x >= 0 && y >= 0 && (x as usize) < n && (y as usize) < m {
                if !charge(&mut work, work_budget) {
                    return MyersOutcome::WorkExceeded;
                }
                if old[x as usize] != new[y as usize] {
                    break;
                }
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n as isize && y >= m as isize {
                found_d = Some(d);
                break 'search;
            }
            k += 2;
        }
    }

    let Some(found_d) = found_d else {
        return MyersOutcome::DistanceExceeded;
    };
    let mut rev: Vec<MiddleOp> = Vec::with_capacity(found_d * 2 + 1);
    let mut x = n as isize;
    let mut y = m as isize;

    for d in (1..=found_d).rev() {
        let row_start = d * d;
        let d_i = d as isize;
        let k = x - y;
        let previous_v = |diagonal: isize| trace[row_start + (diagonal + d_i) as usize];
        let previous_k = if k == -d_i || (k != d_i && previous_v(k - 1) < previous_v(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let previous_x = previous_v(previous_k);
        let previous_y = previous_x - previous_k;

        let (start_x, start_y, edit_op) = if previous_k == k - 1 {
            // Deletion from old advances x between the previous point and the
            // start of this step's snake.
            (
                previous_x + 1,
                previous_y,
                MiddleOp::Delete {
                    old_start: previous_x.max(0) as usize,
                    len: 1,
                },
            )
        } else {
            // Insertion from new advances y.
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
    // Merge adjacent compatible operations in place to avoid a second buffer.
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
