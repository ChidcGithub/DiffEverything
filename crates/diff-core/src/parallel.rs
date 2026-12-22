//! Scoped control over optional worker-thread fan-out.
//!
//! The default is parallel, matching the historical `rayon::join` behavior for
//! direct callers. `DiffEngine::compare` installs a scoped flag matching its
//! effective `--jobs` setting so `--jobs 1` and lazy mode do not initialize
//! rayon's global pool just to run a "parallel" join on independent sides.

use std::cell::Cell;

thread_local! {
    static PARALLEL: Cell<bool> = const { Cell::new(true) };
}

/// Restores the previous scoped parallel setting when dropped.
pub(crate) struct ParallelScope {
    previous: bool,
}

impl Drop for ParallelScope {
    fn drop(&mut self) {
        PARALLEL.with(|flag| flag.set(self.previous));
    }
}

/// Installs `enabled` for the current thread until the returned guard drops.
pub(crate) fn scope(enabled: bool) -> ParallelScope {
    let previous = PARALLEL.with(|flag| flag.replace(enabled));
    ParallelScope { previous }
}

/// True when optional worker-thread fan-out is allowed in this scope.
pub(crate) fn enabled() -> bool {
    PARALLEL.try_with(Cell::get).unwrap_or(true)
}

/// Runs two independent jobs in parallel when allowed, otherwise sequentially
/// on the current thread. The closure bounds match `rayon::join`.
pub(crate) fn join<A, B, F, G>(left: F, right: G) -> (A, B)
where
    A: Send,
    B: Send,
    F: FnOnce() -> A + Send,
    G: FnOnce() -> B + Send,
{
    if enabled() {
        rayon::join(left, right)
    } else {
        (left(), right())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_overrides_and_restores_parallel_flag() {
        assert!(enabled());
        {
            let _serial = scope(false);
            assert!(!enabled());
            let (left, right) = join(|| 1, || 2);
            assert_eq!((left, right), (1, 2));
        }
        assert!(enabled());
    }
}
