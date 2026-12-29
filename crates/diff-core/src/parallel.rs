//! Scoped control over optional worker-thread fan-out.
//!
//! The default is parallel, matching the historical `rayon::join` behavior for
//! direct callers. `DiffEngine::compare` installs a scoped flag matching its
//! effective `--jobs` setting so `--jobs 1` and lazy mode do not initialize
//! rayon's global pool just to run a "parallel" join on independent sides.
//!
//! Worker pools are created lazily and a single bounded worker pool is cached
//! for repeated comparisons. A plain single-file comparison that never reaches
//! a parallel region therefore pays no thread-pool startup cost, while an
//! unusual large `--jobs` value is not retained indefinitely.

use rayon::ThreadPool;
use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock};

thread_local! {
    static PARALLEL: Cell<bool> = const { Cell::new(true) };
    static JOBS: Cell<usize> = const { Cell::new(0) };
    static IN_POOL: Cell<bool> = const { Cell::new(false) };
}

/// Restores the previous scoped parallel setting when dropped.
pub(crate) struct ParallelScope {
    previous_enabled: bool,
    previous_jobs: usize,
}

impl Drop for ParallelScope {
    fn drop(&mut self) {
        PARALLEL.with(|flag| flag.set(self.previous_enabled));
        JOBS.with(|jobs| jobs.set(self.previous_jobs));
    }
}

/// Installs `enabled` for the current thread until the returned guard drops.
#[cfg(test)]
pub(crate) fn scope(enabled: bool) -> ParallelScope {
    let previous_enabled = PARALLEL.with(|flag| flag.replace(enabled));
    let previous_jobs = JOBS.with(Cell::get);
    ParallelScope {
        previous_enabled,
        previous_jobs,
    }
}

/// Installs the effective worker count for the current thread until the
/// returned guard drops. `jobs == 1` disables fan-out; `jobs == 0` leaves
/// rayon's global pool in charge; larger values use a lazily-created, cached
/// pool with at most that many threads.
pub(crate) fn scope_for_jobs(jobs: usize) -> ParallelScope {
    let previous_enabled = PARALLEL.with(|flag| flag.replace(jobs != 1));
    let previous_jobs = JOBS.with(|slot| slot.replace(jobs));
    ParallelScope {
        previous_enabled,
        previous_jobs,
    }
}

/// True when optional worker-thread fan-out is allowed in this scope.
pub(crate) fn enabled() -> bool {
    PARALLEL.try_with(Cell::get).unwrap_or(true)
}

struct RunGuard {
    previous: bool,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        IN_POOL.with(|flag| flag.set(self.previous));
    }
}

const MAX_CACHED_WORKER_THREADS: usize = 64;

type PoolCache = Mutex<Option<(usize, Arc<ThreadPool>)>>;

fn worker_pool(jobs: usize) -> Option<Arc<ThreadPool>> {
    static POOL: OnceLock<PoolCache> = OnceLock::new();
    let cache = POOL.get_or_init(|| Mutex::new(None));
    if let Some((cached_jobs, pool)) = cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        && *cached_jobs == jobs
    {
        return Some(pool.clone());
    }
    let builder = |threads: usize| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .start_handler(|_| {
                IN_POOL.with(|flag| flag.set(true));
            })
            .build()
            .ok()
    };
    let (pool, requested) = match builder(jobs) {
        Some(pool) => (Arc::new(pool), true),
        None => (Arc::new(builder(1)?), false),
    };
    if requested && jobs <= MAX_CACHED_WORKER_THREADS {
        *cache.lock().unwrap_or_else(|error| error.into_inner()) = Some((jobs, pool.clone()));
    }
    Some(pool)
}

/// Runs a potentially-parallel operation inside the scoped worker pool.
///
/// Must only be wrapped around closures that themselves perform fan-out (for
/// example `par_iter` or `join`). Sequential code should not call this, so no
/// worker pool is created unless parallel work is actually requested.
pub(crate) fn run<R: Send>(operation: impl FnOnce() -> R + Send) -> R {
    if !enabled() {
        return operation();
    }
    let jobs = JOBS.try_with(Cell::get).unwrap_or(0);
    let already_in_pool = IN_POOL.try_with(Cell::get).unwrap_or(false);
    if jobs <= 1 || already_in_pool {
        return operation();
    }
    let Some(pool) = worker_pool(jobs) else {
        // Thread creation is only expected to fail under severe resource
        // exhaustion; retain sequential/global behavior rather than losing a
        // result that would otherwise have been computed.
        return operation();
    };
    let previous = IN_POOL.with(|flag| flag.replace(true));
    let _guard = RunGuard { previous };
    pool.install(operation)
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
    if !enabled() {
        return (left(), right());
    }
    run(|| rayon::join(left, right))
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

    #[test]
    fn scoped_jobs_restores_previous_values() {
        let outer = scope_for_jobs(2);
        let inner = scope_for_jobs(1);
        assert!(!enabled());
        drop(inner);
        assert!(enabled());
        drop(outer);
    }
}
