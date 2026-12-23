use std::hint::black_box;
use std::time::{Duration, Instant};

use diff_engine::{DiffEngine, diff_bytes, fast_diff};

const TARGET_NS: f64 = 100.0;
const SAMPLE_WINDOW: Duration = Duration::from_millis(60);
const MIN_ITERS: u64 = 1_000;

fn measure<F, R>(mut operation: F) -> f64
where
    F: FnMut() -> R,
{
    let start = Instant::now();
    let mut iters = 0u64;
    while start.elapsed() < Duration::from_millis(10) || iters < MIN_ITERS {
        black_box(operation());
        iters += 1;
    }
    let elapsed = start.elapsed().as_secs_f64() * 1e9 / iters as f64;
    let sample_iters =
        ((SAMPLE_WINDOW.as_secs_f64() * 1e9) / elapsed.max(1.0)).max(MIN_ITERS as f64) as u64;
    let start = Instant::now();
    for _ in 0..sample_iters {
        black_box(operation());
    }
    start.elapsed().as_secs_f64() * 1e9 / sample_iters as f64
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
}
