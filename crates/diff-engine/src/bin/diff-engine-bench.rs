use std::hint::black_box;
use std::time::{Duration, Instant};

use diff_engine::{AutoDiffEngine, DiffEngine, diff_bytes, fast_diff};

const TARGET_NS: f64 = 100.0;
const SAMPLE_WINDOW: Duration = Duration::from_millis(35);

fn measure<F, R>(mut operation: F) -> f64
where
    F: FnMut() -> R,
{
    // Warm up caches and branch predictors, then calibrate how many iterations
    // fit into the sample window. Slow large cases run only a few times.
    black_box(operation());
    let start = Instant::now();
    black_box(operation());
    let first = start.elapsed().as_secs_f64();
    let iters =
        ((SAMPLE_WINDOW.as_secs_f64() / first.max(1e-9)).round() as u64).clamp(1, 20_000_000);
    let mut best = f64::INFINITY;
    for _ in 0..3 {
        let start = Instant::now();
        for _ in 0..iters {
            black_box(operation());
        }
        let elapsed = start.elapsed().as_secs_f64() * 1e9 / iters as f64;
        best = best.min(elapsed);
    }
    best
}

fn pseudo_random(length: usize, seed: u64) -> Vec<u8> {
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

fn pseudo_random_tokens(length: usize, seed: u64) -> Vec<u64> {
    let mut state = seed;
    let mut out = Vec::with_capacity(length);
    for _ in 0..length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push(state);
    }
    out
}

fn main() {
    let text_64: Vec<u8> = (0..64).map(|index| (index as u8).wrapping_mul(7)).collect();
    let mut text_64_changed = text_64.clone();
    text_64_changed[31] ^= 0x5a;

    let text_256: Vec<u8> = (0..256)
        .map(|index| (index as u8).wrapping_mul(13))
        .collect();
    let mut text_256_append = text_256.clone();
    text_256_append.extend_from_slice(b"append!!");
    let mut text_256_prepend = b"prepend!".to_vec();
    text_256_prepend.extend_from_slice(&text_256);
    let mut text_256_mid = text_256.clone();
    text_256_mid.splice(120..128, b"12345678".iter().copied());

    let text_4096: Vec<u8> = (0..4096)
        .map(|index| (index as u8).wrapping_mul(31))
        .collect();
    let mut text_4096_changed = text_4096.clone();
    text_4096_changed[2048] ^= 1;

    let engine = DiffEngine::new();
    let auto_engine = AutoDiffEngine::new();

    let sparse_old = pseudo_random(512 * 1024, 0x1234_5678_9abc_def0);
    let mut sparse_new = sparse_old.clone();
    for index in (1024..506 * 1024).step_by(1024) {
        sparse_new[index] ^= 0x5a;
    }
    let dense_old = pseudo_random(64 * 1024, 0x0bad_f00d_dead_beef);
    let dense_new = pseudo_random(64 * 1024, 0xfeed_face_cafe_babe);

    let cases: Vec<(&str, f64, bool)> = vec![
        (
            "fast_diff equal 16 B",
            measure(|| fast_diff(black_box(&text_64[..16]), black_box(&text_64[..16]))),
            true,
        ),
        (
            "fast_diff equal 64 B",
            measure(|| fast_diff(black_box(&text_64), black_box(&text_64))),
            true,
        ),
        (
            "fast_diff 1-byte change 64 B",
            measure(|| fast_diff(black_box(&text_64), black_box(&text_64_changed))),
            true,
        ),
        (
            "fast_diff append 8 B / 256 B",
            measure(|| fast_diff(black_box(&text_256), black_box(&text_256_append))),
            true,
        ),
        (
            "fast_diff prepend 8 B / 256 B",
            measure(|| fast_diff(black_box(&text_256), black_box(&text_256_prepend))),
            true,
        ),
        (
            "fast_diff middle replace 8 B / 256 B",
            measure(|| fast_diff(black_box(&text_256), black_box(&text_256_mid))),
            true,
        ),
        (
            "fast_diff 1-byte change 4 KiB",
            measure(|| fast_diff(black_box(&text_4096), black_box(&text_4096_changed))),
            false,
        ),
        (
            "diff_bytes equal 64 B",
            measure(|| diff_bytes(black_box(&text_64), black_box(&text_64))),
            true,
        ),
        (
            "diff_bytes 1-byte change 64 B",
            measure(|| engine.diff_bytes(black_box(&text_64), black_box(&text_64_changed))),
            true,
        ),
        (
            "diff_bytes append 8 B / 256 B",
            measure(|| engine.diff_bytes(black_box(&text_256), black_box(&text_256_append))),
            true,
        ),
    ];

    println!("diff-engine benchmark (release, ns/iter, target fast paths <= {TARGET_NS:.0} ns)");
    let mut fast_pass = 0usize;
    let mut fast_total = 0usize;
    for (name, ns, target) in &cases {
        let status = if *target {
            fast_total += 1;
            if *ns <= TARGET_NS {
                fast_pass += 1;
                "OK"
            } else {
                "SLOW"
            }
        } else {
            "info"
        };
        println!("{name:<38} {ns:>10.2} ns/iter  [{status}]");
    }
    println!("{fast_pass}/{fast_total} fast paths within {TARGET_NS:.0} ns");

    println!("\nlarge diff auto dispatch (small-file acceleration)");
    let sparse_exact =
        measure(|| engine.diff_bytes(black_box(&sparse_old), black_box(&sparse_new)));
    let sparse_auto =
        measure(|| auto_engine.diff_bytes(black_box(&sparse_old), black_box(&sparse_new)));
    let sparse_strategy = auto_engine.diff(&sparse_old, &sparse_new).strategy;
    println!(
        "sparse 512 KiB exact {:>10.2} us  auto {:>10.2} us  {:>6.2}x  {sparse_strategy:?}",
        sparse_exact / 1e3,
        sparse_auto / 1e3,
        sparse_exact / sparse_auto.max(1.0)
    );
    let dense_exact = measure(|| engine.diff_bytes(black_box(&dense_old), black_box(&dense_new)));
    let dense_auto =
        measure(|| auto_engine.diff_bytes(black_box(&dense_old), black_box(&dense_new)));
    let dense_strategy = auto_engine.diff(&dense_old, &dense_new).strategy;
    println!(
        "dense  64 KiB exact {:>10.2} us  auto {:>10.2} us  {:>6.2}x  {dense_strategy:?}",
        dense_exact / 1e3,
        dense_auto / 1e3,
        dense_exact / dense_auto.max(1.0)
    );

    let token_engine = AutoDiffEngine::new().with_token_exact_work_budget(0);
    let periodic_old: Vec<u64> = (0..100_000).map(|index| (index % 7) as u64).collect();
    let mut periodic_new = periodic_old.clone();
    for index in (0..99_000).step_by(1_000) {
        periodic_new[index] = 99;
    }
    let token_old = pseudo_random_tokens(100_000, 0x1234_5678_9abc_def0);
    let mut token_sparse = token_old.clone();
    for (index, slot) in token_sparse.iter_mut().enumerate() {
        if index % 1_000 == 0 {
            *slot ^= 0x5a5a_5a5a_5a5a_5a5a;
        }
    }
    let mut token_dense_edits = token_old.clone();
    for (index, slot) in token_dense_edits.iter_mut().enumerate() {
        if index % 17 == 0 {
            *slot ^= 0x5a5a_5a5a_5a5a_5a5a;
        }
    }
    let token_dense_new = pseudo_random_tokens(100_000, 0xfeed_face_cafe_babe);
    let token_cases: Vec<(&str, &[u64], &[u64])> = vec![
        ("periodic 100k tokens", &periodic_old, &periodic_new),
        ("sparse   100k tokens", &token_old, &token_sparse),
        ("dense    100k tokens", &token_old, &token_dense_new),
        ("every-17 100k tokens", &token_old, &token_dense_edits),
    ];
    println!("\ntoken chunked dispatch (exact work budget disabled)");
    for (name, old, new) in token_cases {
        let us = measure(|| token_engine.diff_tokens(black_box(old), black_box(new)));
        let result = token_engine.diff_tokens(old, new);
        println!(
            "{name:<22} {:>10.2} us  edit={:<6} {:?}",
            us / 1e3,
            result.diff.edit_cost(),
            result.strategy
        );
    }
}
