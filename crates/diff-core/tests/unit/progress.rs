//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::sync::Barrier;

#[test]
fn only_one_worker_can_own_the_entry_bar() {
    let handle = ProgressHandle::new(true);
    let outer = handle
        .try_start_entry("outer", 100)
        .expect("first worker claims the bar");

    let clone = handle.clone();
    let other = std::thread::spawn(move || clone.try_start_entry("other", 100).is_some())
        .join()
        .unwrap();
    assert!(!other, "a second worker must not steal the shared bar");

    drop(outer);
    let clone = handle.clone();
    let next = std::thread::spawn(move || clone.try_start_entry("next", 100).is_some())
        .join()
        .unwrap();
    assert!(next, "the bar should be claimable after the owner drops it");
    handle.finish();
}

#[test]
fn the_same_worker_may_replace_its_bar_with_a_nested_entry() {
    let handle = ProgressHandle::new(true);
    let outer = handle.try_start_entry("outer", 100).expect("outer entry");
    let nested = handle
        .try_start_entry("nested", 100)
        .expect("same-thread nested entry");
    drop(nested);
    drop(outer);
    handle.finish();
}

#[test]
fn concurrent_ticker_creation_starts_only_one_thread() {
    let handle = ProgressHandle::new(true);
    let barrier = Arc::new(Barrier::new(8));
    let mut workers = Vec::new();
    for _ in 0..8 {
        let handle = handle.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            handle.start_ticker();
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(
        handle.inner.ticker_starts.load(Ordering::Relaxed),
        1,
        "a race must not detach duplicate tickers"
    );
    handle.finish();
}
