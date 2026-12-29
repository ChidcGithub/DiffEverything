use diff_engine::{
    AutoDiffEngine, DiffEngine, DiffStrategy, EditOp, TokenEditOp, auto_diff, auto_diff_tokens,
    fast_diff,
};

fn naive_trim(old: &[u8], new: &[u8]) -> (usize, usize, usize, usize) {
    let common = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < common && old[prefix] == new[prefix] {
        prefix += 1;
    }
    if prefix == common {
        return (prefix, 0, old.len() - prefix, new.len() - prefix);
    }
    let max_suffix = common - prefix;
    let mut suffix = 0;
    while suffix < max_suffix && old[old.len() - suffix - 1] == new[new.len() - suffix - 1] {
        suffix += 1;
    }
    (
        prefix,
        suffix,
        old.len() - prefix - suffix,
        new.len() - prefix - suffix,
    )
}

fn lcs_len(old: &[u8], new: &[u8]) -> usize {
    let mut previous = vec![0usize; new.len() + 1];
    let mut current = vec![0usize; new.len() + 1];
    for &old_byte in old {
        current[0] = 0;
        for (index, &new_byte) in new.iter().enumerate() {
            current[index + 1] = if old_byte == new_byte {
                previous[index] + 1
            } else {
                previous[index + 1].max(current[index])
            };
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[new.len()]
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

#[test]
fn fast_diff_exhaustive_small_inputs() {
    let mut inputs: Vec<Vec<u8>> = vec![Vec::new()];
    for length in 1..=4 {
        for bits in 0..(1usize << length) {
            let bytes = (0..length)
                .map(|index| ((bits >> index) & 1) as u8)
                .collect();
            inputs.push(bytes);
        }
    }
    for old in &inputs {
        for new in &inputs {
            let trimmed = fast_diff(old, new);
            let expected = naive_trim(old, new);
            assert_eq!(
                (
                    trimmed.common_prefix,
                    trimmed.common_suffix,
                    trimmed.old_middle_len,
                    trimmed.new_middle_len,
                ),
                expected,
                "old={old:?} new={new:?}"
            );
            assert_eq!(trimmed.is_equal(), old == new, "old={old:?} new={new:?}");
            assert_eq!(
                trimmed.old_middle(old),
                &old[expected.0..old.len() - expected.1]
            );
            assert_eq!(
                trimmed.new_middle(new),
                &new[expected.0..new.len() - expected.1]
            );
        }
    }
}

#[test]
fn fast_diff_equal_aliasing_and_distinct_buffers() {
    let data = b"the quick brown fox jumps over the lazy dog";
    let trimmed = fast_diff(data, data);
    assert!(trimmed.is_equal());
    assert_eq!(trimmed.common_prefix, data.len());

    let other = data.to_vec();
    let trimmed = fast_diff(data, &other);
    assert!(trimmed.is_equal());
    assert_eq!(trimmed.common_prefix, data.len());
}

#[test]
fn diff_bytes_handles_edge_cases() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"", b""),
        (b"", b"abc"),
        (b"abc", b""),
        (b"abc", b"abc"),
        (b"abc", b"abd"),
        (b"abcdef", b"abXdef"),
        (b"abcdef", b"abc"),
        (b"abc", b"abcdef"),
        (b"abcdef", b"Xabcdef"),
        (b"abcdef", b"abcdefX"),
        (b"abcdef", b"XY"),
        (b"aaaaaa", b"aaaa"),
        (b"aaaa", b"aaaaaa"),
        (b"ababab", b"bababa"),
    ];
    for &(old, new) in cases {
        let diff = DiffEngine::new().diff_bytes(old, new);
        assert!(!diff.truncated, "old={old:?} new={new:?}");
        assert_eq!(
            diff.apply_with_inserts(old, new).as_deref(),
            Some(new),
            "old={old:?} new={new:?} ops={:?}",
            diff.ops
        );
        assert_eq!(diff.is_equal(), old == new, "old={old:?} new={new:?}");
        if old == new {
            if old.is_empty() {
                assert!(diff.ops.is_empty());
            } else {
                assert_eq!(
                    diff.ops,
                    vec![EditOp::Equal {
                        old_start: 0,
                        new_start: 0,
                        len: old.len(),
                    }]
                );
            }
        }
        let expected_cost = old.len() + new.len() - 2 * lcs_len(old, new);
        assert_eq!(
            diff.edit_cost(),
            expected_cost,
            "old={old:?} new={new:?} ops={:?}",
            diff.ops
        );
    }
}

#[test]
fn diff_bytes_random_minimal_and_lossless() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let engine = DiffEngine::with_max_edit_distance(256);
    for _ in 0..500 {
        let old_len = rng.below(33);
        let new_len = rng.below(33);
        let old: Vec<u8> = (0..old_len).map(|_| b'a' + rng.below(4) as u8).collect();
        let new: Vec<u8> = (0..new_len).map(|_| b'a' + rng.below(4) as u8).collect();
        let diff = engine.diff_bytes(&old, &new);
        assert!(!diff.truncated, "old={old:?} new={new:?}");
        assert_eq!(
            diff.apply_with_inserts(&old, &new).as_deref(),
            Some(new.as_slice()),
            "old={old:?} new={new:?} ops={:?}",
            diff.ops
        );
        let expected_cost = old.len() + new.len() - 2 * lcs_len(&old, &new);
        assert_eq!(
            diff.edit_cost(),
            expected_cost,
            "old={old:?} new={new:?} ops={:?}",
            diff.ops
        );
        let mut old_cursor = 0;
        let mut new_cursor = 0;
        for op in &diff.ops {
            match *op {
                EditOp::Equal {
                    old_start,
                    new_start,
                    len,
                } => {
                    assert_eq!(old_start, old_cursor);
                    assert_eq!(new_start, new_cursor);
                    assert!(len > 0);
                    old_cursor += len;
                    new_cursor += len;
                }
                EditOp::Delete { old_start, len } => {
                    assert_eq!(old_start, old_cursor);
                    assert!(len > 0);
                    old_cursor += len;
                }
                EditOp::Insert { new_start, len } => {
                    assert_eq!(new_start, new_cursor);
                    assert!(len > 0);
                    new_cursor += len;
                }
            }
        }
        assert_eq!(old_cursor, old.len());
        assert_eq!(new_cursor, new.len());
    }
}

#[test]
fn diff_bytes_respects_edit_distance_cap() {
    let old = b"aaaaaaaaaaaaaaaaaaaa";
    let new = b"bbbbbbbbbbbbbbbbbbbb";
    let capped = DiffEngine::with_max_edit_distance(8).diff_bytes(old, new);
    assert!(capped.truncated);
    assert_eq!(
        capped.apply_with_inserts(old, new).as_deref(),
        Some(&new[..])
    );
    assert_eq!(capped.edit_cost(), old.len() + new.len());

    let zero = DiffEngine::with_max_edit_distance(0).diff_bytes(b"abc", b"abd");
    assert!(zero.truncated);
    assert_eq!(
        zero.apply_with_inserts(b"abc", b"abd").as_deref(),
        Some(&b"abd"[..])
    );

    let one = DiffEngine::with_max_edit_distance(1).diff_bytes(b"abc", b"abd");
    assert!(one.truncated);
    assert_eq!(
        one.apply_with_inserts(b"abc", b"abd").as_deref(),
        Some(&b"abd"[..])
    );

    let sufficient = DiffEngine::with_max_edit_distance(4).diff_bytes(b"abc", b"axc");
    assert!(!sufficient.truncated);
    assert_eq!(sufficient.edit_cost(), 2);
}

#[test]
fn diff_bytes_random_cap_semantics() {
    let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
    for _ in 0..500 {
        let old_len = rng.below(41);
        let new_len = rng.below(41);
        let old: Vec<u8> = (0..old_len).map(|_| b'a' + rng.below(5) as u8).collect();
        let new: Vec<u8> = (0..new_len).map(|_| b'a' + rng.below(5) as u8).collect();
        let cap = rng.below(16);
        let diff = DiffEngine::with_max_edit_distance(cap).diff_bytes(&old, &new);
        assert_eq!(
            diff.apply_with_inserts(&old, &new).as_deref(),
            Some(new.as_slice()),
            "old={old:?} new={new:?} cap={cap} ops={:?}",
            diff.ops
        );
        let expected_cost = old.len() + new.len() - 2 * lcs_len(&old, &new);
        if diff.truncated {
            assert!(
                expected_cost > cap,
                "old={old:?} new={new:?} cap={cap} cost={expected_cost}"
            );
        } else {
            assert_eq!(
                diff.edit_cost(),
                expected_cost,
                "old={old:?} new={new:?} cap={cap} ops={:?}",
                diff.ops
            );
        }
    }
}

#[test]
fn apply_with_inserts_rejects_inconsistent_scripts() {
    let diff = diff_bytes_for(b"abc", b"axc");
    // Inserted bytes come from the second argument, so changing only the
    // inserted region still produces a consistent application.
    assert_eq!(
        diff.apply_with_inserts(b"abc", b"ayc").as_deref(),
        Some(&b"ayc"[..])
    );
    // Equal regions must match on both sides.
    assert_eq!(diff.apply_with_inserts(b"abc", b"ayd"), None);
    assert_eq!(diff.apply_with_inserts(b"abd", b"axc"), None);
    assert_eq!(diff.apply(b"abc"), None);
}

fn diff_bytes_for(old: &[u8], new: &[u8]) -> diff_engine::Diff {
    DiffEngine::new().diff_bytes(old, new)
}

fn assert_token_script_is_well_formed(diff: &diff_engine::TokenDiff, old: &[u64], new: &[u64]) {
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;
    for op in &diff.ops {
        match *op {
            TokenEditOp::Equal {
                old_start,
                new_start,
                len,
            } => {
                assert_eq!(old_start, old_cursor);
                assert_eq!(new_start, new_cursor);
                assert!(len > 0);
                assert_eq!(
                    old[old_cursor..old_cursor + len],
                    new[new_cursor..new_cursor + len]
                );
                old_cursor += len;
                new_cursor += len;
            }
            TokenEditOp::Delete { old_start, len } => {
                assert_eq!(old_start, old_cursor);
                assert!(len > 0);
                old_cursor += len;
            }
            TokenEditOp::Insert { new_start, len } => {
                assert_eq!(new_start, new_cursor);
                assert!(len > 0);
                new_cursor += len;
            }
        }
    }
    assert_eq!(old_cursor, old.len());
    assert_eq!(new_cursor, new.len());
}

#[test]
fn auto_token_engine_preserves_repeated_line_matches() {
    let old: Vec<u64> = (0..6_000).map(|index| index % 5).collect();
    let mut new = old.clone();
    for index in (0..=5_900).step_by(100) {
        new[index] = 9;
    }
    let result = auto_diff_tokens(&old, &new);
    assert_eq!(result.strategy, DiffStrategy::SmallFile);
    assert!(!result.diff.truncated);
    assert_token_script_is_well_formed(&result.diff, &old, &new);
    assert_eq!(result.diff.edit_cost(), 60 * 2);
}

#[test]
fn auto_token_engine_large_periodic_quality() {
    let old: Vec<u64> = (0..9_000).map(|index| index % 5).collect();
    let mut new = old.clone();
    let mut changes = 0usize;
    for index in (0..=8_800).step_by(100) {
        new[index] = 9;
        changes += 1;
    }
    let result = auto_diff_tokens(&old, &new);
    assert_eq!(result.strategy, DiffStrategy::SmallFile);
    assert!(!result.diff.truncated);
    assert_token_script_is_well_formed(&result.diff, &old, &new);
    assert_eq!(result.diff.edit_cost(), changes * 2);
}

#[test]
fn auto_token_engine_chunked_uses_small_files() {
    let mut state = 0x243f_6a88_85a3_08d3u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let old: Vec<u64> = (0..9_000).map(|_| next()).collect();
    let mut new = old.clone();
    let mut changes = 0usize;
    for index in (0..=8_500).step_by(500) {
        new[index] = next();
        changes += 1;
    }
    let engine = AutoDiffEngine::new().with_token_exact_work_budget(0);
    let result = engine.diff_tokens(&old, &new);
    assert!(
        matches!(
            result.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        result.strategy
    );
    assert!(!result.diff.truncated);
    assert_token_script_is_well_formed(&result.diff, &old, &new);
    assert_eq!(result.diff.edit_cost(), changes * 2);
}

#[test]
fn auto_token_engine_random_reconstructs_losslessly() {
    let mut rng = XorShift(0xa076_1d64_78bd_642f);
    for case in 0..120 {
        let old_len = rng.below(180);
        let old: Vec<u64> = (0..old_len).map(|_| rng.below(8) as u64).collect();
        let mut new = old.clone();
        for _ in 0..rng.below(6) {
            match rng.below(3) {
                0 if !new.is_empty() => {
                    let index = rng.below(new.len());
                    new[index] = rng.below(12) as u64;
                }
                1 if !new.is_empty() => {
                    let index = rng.below(new.len());
                    let remove = rng.below(4).min(new.len() - index);
                    new.drain(index..index + remove);
                }
                _ => {
                    let index = rng.below(new.len() + 1);
                    let insert: Vec<u64> =
                        (0..rng.below(4)).map(|_| rng.below(12) as u64).collect();
                    new.splice(index..index, insert);
                }
            }
        }
        let engine = AutoDiffEngine::new()
            .with_small_file_limit(16)
            .with_max_edit_distance(1_000_000)
            .with_token_exact_work_budget(0);
        let first = engine.diff_tokens(&old, &new);
        let second = engine.diff_tokens(&old, &new);
        assert_eq!(first, second, "case {case}");
        assert_token_script_is_well_formed(&first.diff, &old, &new);
    }
}

fn assert_script_is_well_formed(diff: &diff_engine::Diff, old: &[u8], new: &[u8]) {
    assert_eq!(
        diff.apply_with_inserts(old, new).as_deref(),
        Some(new),
        "old_len={} new_len={} ops={:?}",
        old.len(),
        new.len(),
        diff.ops
    );
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;
    for op in &diff.ops {
        match *op {
            EditOp::Equal {
                old_start,
                new_start,
                len,
            } => {
                assert_eq!(old_start, old_cursor);
                assert_eq!(new_start, new_cursor);
                assert!(len > 0);
                assert_eq!(
                    &old[old_cursor..old_cursor + len],
                    &new[new_cursor..new_cursor + len]
                );
                old_cursor += len;
                new_cursor += len;
            }
            EditOp::Delete { old_start, len } => {
                assert_eq!(old_start, old_cursor);
                assert!(len > 0);
                old_cursor += len;
            }
            EditOp::Insert { new_start, len } => {
                assert_eq!(new_start, new_cursor);
                assert!(len > 0);
                new_cursor += len;
            }
        }
    }
    assert_eq!(old_cursor, old.len());
    assert_eq!(new_cursor, new.len());
}

fn pseudo_random_bytes(length: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(length);
    for _ in 0..length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state >> 24) as u8);
    }
    out
}

#[test]
fn auto_engine_dispatches_small_and_chunked_paths() {
    let direct = auto_diff(b"abc", b"axc");
    assert_eq!(direct.strategy, DiffStrategy::Direct);
    assert_eq!(direct.diff, DiffEngine::new().diff_bytes(b"abc", b"axc"));

    let small = AutoDiffEngine::new().diff(b"abcdefgh", b"abXdefYh");
    assert_eq!(small.strategy, DiffStrategy::SmallFile);
    assert!(!small.diff.truncated);
    assert_script_is_well_formed(&small.diff, b"abcdefgh", b"abXdefYh");

    let old = pseudo_random_bytes(128 * 1024, 0x1234_5678_9abc_def0);
    let mut new = old.clone();
    for index in (1024..122 * 1024).step_by(1024) {
        new[index] ^= 0x5a;
    }
    let auto = auto_diff(&old, &new);
    assert!(
        matches!(
            auto.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        auto.strategy
    );
    assert!(!auto.diff.truncated);
    assert_script_is_well_formed(&auto.diff, &old, &new);
    let mutation_count = (1024..122 * 1024).step_by(1024).count();
    assert_eq!(auto.diff.edit_cost(), mutation_count * 2);
}

#[test]
fn auto_engine_dense_large_diff_is_deterministic_and_valid() {
    let old = pseudo_random_bytes(64 * 1024, 0x0bad_f00d_dead_beef);
    let new = pseudo_random_bytes(64 * 1024, 0xfeed_face_cafe_babe);
    let engine = AutoDiffEngine::new();
    let first = engine.diff(&old, &new);
    let second = engine.diff(&old, &new);
    assert_eq!(first, second);
    assert!(first.diff.truncated);
    assert!(matches!(
        first.strategy,
        DiffStrategy::Chunked { anchors: 0, .. }
    ));
    assert_script_is_well_formed(&first.diff, &old, &new);
}

#[test]
fn auto_engine_chunked_handles_large_insertions_and_deletions() {
    let old = pseudo_random_bytes(128 * 1024, 0x1122_3344_5566_7788);
    let mut new = old.clone();
    new.drain(96 * 1024..96 * 1024 + 256);
    new.splice(
        60 * 1024..60 * 1024,
        pseudo_random_bytes(512, 0x99aa_bbcc_ddee_ff00),
    );
    let auto = auto_diff(&old, &new);
    assert!(
        matches!(
            auto.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        auto.strategy
    );
    assert!(!auto.diff.truncated);
    assert_script_is_well_formed(&auto.diff, &old, &new);
    assert_eq!(auto.diff.edit_cost(), 512 + 256);
}

#[test]
fn auto_engine_edge_configurations_are_valid() {
    let mut rng = XorShift(0x6a09_e667_f3bc_c908);
    for limit in [0usize, 1, 2, 7, 64] {
        for cap in [0usize, 1, 2, 5, 16] {
            let engine = AutoDiffEngine::new()
                .with_small_file_limit(limit)
                .with_max_edit_distance(cap);
            for case in 0..8 {
                let old_len = rng.below(260);
                let new_len = rng.below(260);
                let old: Vec<u8> = (0..old_len).map(|_| b'a' + rng.below(4) as u8).collect();
                let new: Vec<u8> = (0..new_len).map(|_| b'a' + rng.below(4) as u8).collect();
                let first = engine.diff(&old, &new);
                let second = engine.diff(&old, &new);
                assert_eq!(first, second, "limit={limit} cap={cap} case={case}");
                assert_script_is_well_formed(&first.diff, &old, &new);
                let cost = old.len() + new.len() - 2 * lcs_len(&old, &new);
                let middle_total = {
                    let trimmed = fast_diff(&old, &new);
                    trimmed.old_middle_len + trimmed.new_middle_len
                };
                if middle_total <= limit && !first.diff.truncated {
                    assert_eq!(first.diff.edit_cost(), cost, "limit={limit} cap={cap}");
                }
            }
        }
    }
}

#[test]
fn diff_bytes_larger_random_inputs_stay_minimal_or_truncated() {
    let mut rng = XorShift(0xbb67_ae85_84ca_a73b);
    for case in 0..120 {
        let old_len = rng.below(96);
        let new_len = rng.below(96);
        let old: Vec<u8> = (0..old_len).map(|_| b'a' + rng.below(3) as u8).collect();
        let new: Vec<u8> = (0..new_len).map(|_| b'a' + rng.below(3) as u8).collect();
        let cap = rng.below(80);
        let diff = DiffEngine::with_max_edit_distance(cap).diff_bytes(&old, &new);
        assert_script_is_well_formed(&diff, &old, &new);
        let cost = old.len() + new.len() - 2 * lcs_len(&old, &new);
        if diff.truncated {
            assert!(cost > cap, "case={case} cost={cost} cap={cap}");
        } else {
            assert_eq!(diff.edit_cost(), cost, "case={case} cap={cap}");
        }
    }
}

#[test]
fn concurrent_and_repeated_engine_calls_are_stable() {
    let mut handles = Vec::new();
    for thread_index in 0..4u64 {
        handles.push(std::thread::spawn(move || {
            let mut rng = XorShift(0x9e37_79b9_7f4a_7c15 ^ thread_index);
            for case in 0..80 {
                let old_len = 1 + rng.below(1500);
                let new_len = 1 + rng.below(1500);
                let old: Vec<u8> = (0..old_len).map(|_| b'a' + rng.below(8) as u8).collect();
                let new: Vec<u8> = (0..new_len).map(|_| b'a' + rng.below(8) as u8).collect();
                let cap = 1 + rng.below(96);
                let engine = DiffEngine::with_max_edit_distance(cap);
                let first = engine.diff_bytes(&old, &new);
                let second = engine.diff_bytes(&old, &new);
                assert_eq!(first, second, "thread={thread_index} case={case}");
                assert_script_is_well_formed(&first, &old, &new);
                let cost = old.len() + new.len() - 2 * lcs_len(&old, &new);
                if !first.truncated {
                    assert_eq!(first.edit_cost(), cost, "thread={thread_index} case={case}");
                } else {
                    assert!(cost > cap, "thread={thread_index} case={case}");
                }

                let auto_a = auto_diff(&old, &new);
                let auto_b = auto_diff(&old, &new);
                assert_eq!(auto_a, auto_b, "auto thread={thread_index} case={case}");
                assert_script_is_well_formed(&auto_a.diff, &old, &new);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread panicked");
    }
}

#[test]
fn auto_engine_random_chunked_reconstructs_losslessly() {
    let mut rng = XorShift(0x517c_c1b7_2722_0a95);
    for case in 0..120 {
        let base_len = if case % 3 == 0 {
            rng.below(256)
        } else {
            rng.below(4096)
        };
        let base: Vec<u8> = (0..base_len).map(|_| b'a' + rng.below(6) as u8).collect();
        let mut new = base.clone();
        let edits = rng.below(8);
        for _ in 0..edits {
            match rng.below(3) {
                0 if !new.is_empty() => {
                    let index = rng.below(new.len());
                    new[index] = b'a' + rng.below(6) as u8;
                }
                1 if !new.is_empty() => {
                    let index = rng.below(new.len());
                    let remove = rng.below(16).min(new.len() - index);
                    new.drain(index..index + remove);
                }
                _ => {
                    let index = rng.below(new.len() + 1);
                    let insert: Vec<u8> = (0..rng.below(16))
                        .map(|_| b'a' + rng.below(6) as u8)
                        .collect();
                    new.splice(index..index, insert);
                }
            }
        }
        let engine = AutoDiffEngine::new().with_small_file_limit(64);
        let first = engine.diff(&base, &new);
        let second = engine.diff(&base, &new);
        assert_eq!(first, second);
        assert_script_is_well_formed(&first.diff, &base, &new);
    }
}

#[test]
fn auto_engine_chunked_recovers_edits_between_chunk_boundaries() {
    let old = pseudo_random_bytes(24 * 1024, 0x6a09_e667_f3bc_c908);
    let mut new = old.clone();
    for index in (0..new.len()).step_by(65) {
        new[index] ^= 0xff;
    }
    let changes = (0..new.len()).step_by(65).count();
    let auto = auto_diff(&old, &new);
    assert!(
        matches!(
            auto.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        auto.strategy
    );
    assert!(!auto.diff.truncated);
    assert_script_is_well_formed(&auto.diff, &old, &new);
    assert_eq!(auto.diff.edit_cost(), changes * 2);
}

#[test]
fn auto_token_engine_chunked_periodic_preserves_minimal_edits() {
    let old: Vec<u64> = (0..12_000).map(|index| (index % 7) as u64).collect();
    let mut new = old.clone();
    let mut changes = 0usize;
    for index in (0..=11_000).step_by(1000) {
        new[index] = 99;
        changes += 1;
    }
    let engine = AutoDiffEngine::new().with_token_exact_work_budget(0);
    let first = engine.diff_tokens(&old, &new);
    let second = engine.diff_tokens(&old, &new);
    assert_eq!(first, second);
    assert!(
        matches!(
            first.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        first.strategy
    );
    assert!(!first.diff.truncated);
    assert_token_script_is_well_formed(&first.diff, &old, &new);
    assert_eq!(first.diff.edit_cost(), changes * 2);
}

#[test]
fn auto_token_engine_chunked_recovers_dense_edits_and_constant_runs() {
    let mut state = 0x243f_6a88_85a3_08d3u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let old: Vec<u64> = (0..6_000).map(|_| next()).collect();
    let mut new = old.clone();
    let mut changes = 0usize;
    for index in (0..old.len()).step_by(17) {
        new[index] = next();
        changes += 1;
    }
    let engine = AutoDiffEngine::new().with_token_exact_work_budget(0);
    let result = engine.diff_tokens(&old, &new);
    assert!(
        matches!(
            result.strategy,
            DiffStrategy::Chunked { anchors, .. } if anchors > 0
        ),
        "strategy={:?}",
        result.strategy
    );
    assert!(!result.diff.truncated);
    assert_token_script_is_well_formed(&result.diff, &old, &new);
    assert_eq!(result.diff.edit_cost(), changes * 2);

    let constant = vec![7u64; 5_000];
    let mut changed = constant.clone();
    changed.splice(2_000..2_000, (0..100u64).map(|index| 1_000 + index));
    changed[500] = 99;
    let result = engine.diff_tokens(&constant, &changed);
    assert!(!result.diff.truncated);
    assert_token_script_is_well_formed(&result.diff, &constant, &changed);
    assert_eq!(result.diff.edit_cost(), 102);
}
