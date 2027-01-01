//! The order and granularity the per-file loop hands work to the pool in.
//!
//! An indexed `par_iter` over the file list lets rayon cut it into contiguous
//! runs of files, and a worker folds its run sequentially: nothing in a run that
//! has started can be stolen. Discovery sorts by path, so the costly files of a
//! repository (generated bindings, vendored sources) sit next to each other and
//! land in one run, and the other workers go idle while that one finishes.
//! Per-file cost spans four orders of magnitude, so instead every file is its own
//! unit, pulled from a shared queue in descending size order: the biggest files
//! start first, the small ones fill in behind them, and the loop ends close to
//! `total work / workers` (greedy longest-first list scheduling).

use rayon::prelude::*;

use crate::discover::DiscoveredFile;

/// Pair each file with its loop input, largest file first. Size is a proxy for
/// cost that needs one `stat`, not a read. The caller supplies the size it already
/// knows (the fast path's stat, or the resolution's record); only a file it cannot
/// size is stat'ed here, and one that cannot be stat'ed sorts last and fails where it
/// is read. The sort is stable, so equal sizes keep discovery order.
pub(super) fn largest_first<T: Send>(
    files: &[DiscoveredFile],
    inputs: Vec<T>,
    size: impl Fn(&T) -> Option<u64> + Sync + Send,
) -> Vec<(&DiscoveredFile, T)> {
    let mut work: Vec<(u64, (&DiscoveredFile, T))> = files
        .par_iter()
        .zip(inputs)
        .map(|(file, input)| {
            let size = size(&input).unwrap_or_else(|| std::fs::metadata(&file.path).map_or(0, |m| m.len()));
            (size, (file, input))
        })
        .collect();
    work.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
    work.into_iter().map(|(_, item)| item).collect()
}

/// Run `op` over `work` with every item an independent unit, an idle worker
/// taking the next item in order. Results come back in completion order; the
/// callers sort them by path before anything reads them.
///
/// An item the run's stop (cancel or deadline) reaches before it starts is not run and has no
/// result, so a stopped loop returns fewer results than it was given items.
pub(super) fn run_each<T, R, F>(work: Vec<T>, op: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync + Send,
{
    // A caller that pinned a RunContext on this thread expects its services (a tool executor,
    // budgets, trust mode) in the run. A rootless run executes on the global pool, so enter the
    // caller's context for each item; a rooted run's workers already carry it and re-entering the
    // same context is a no-op restore. Without a caller context, leave whatever a worker holds:
    // a worker inside another run's nested parallel section still has that run's context entered,
    // and may take this run's item, which must not use the other run's services.
    let pinned = poly_config::RunContext::current();
    // A `tracing` span is thread-local, so the root run span a caller entered would stop at this
    // boundary and every engine span would become a separate root. Capture it here and enter it on
    // each item, which is what makes an exported trace one tree (ADR 0109).
    let parent = tracing::Span::current();
    work.into_iter()
        .par_bridge()
        .filter_map(|item| {
            // Entered before the stop check as well: the check reads the context pinned here.
            let _entered = match &pinned {
                Some(context) => context.enter(),
                None => poly_config::RunContext::leave(),
            };
            let _span = parent.enter();
            poly_config::run_context::check_stopped().ok().map(|()| op(item))
        })
        .collect()
}

/// Separate the per-file loop's successes from its failures.
pub(super) fn split_outcomes<T, E>(outcomes: Vec<Result<T, E>>) -> (Vec<T>, Vec<E>) {
    let mut oks = Vec::with_capacity(outcomes.len());
    let mut errs = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(value) => oks.push(value),
            Err(error) => errs.push(error),
        }
    }
    (oks, errs)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use poly_config::trust::TrustMode;
    use poly_engine_api::tool_executor::{RunContextToolsExt, ToolExecutor, ToolInvocation, ToolOutput, ToolRunConfig};

    use super::*;
    use crate::language::Language;

    #[derive(Debug)]
    struct Canned;

    impl ToolExecutor for Canned {
        fn run(&self, _call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::exited(0, Vec::new(), Vec::new()))
        }
    }

    fn discovered(path: &std::path::Path) -> DiscoveredFile {
        DiscoveredFile {
            path: path.to_path_buf(),
            language: Language::Python,
            config_id: 0,
        }
    }

    #[test]
    fn the_largest_file_comes_first_and_ties_keep_discovery_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sizes = [("a", 10), ("b", 300), ("c", 10), ("d", 0), ("e", 50)];
        let files: Vec<DiscoveredFile> = sizes
            .iter()
            .map(|(name, len)| {
                let path = dir.path().join(name);
                std::fs::write(&path, "x".repeat(*len)).expect("write");
                discovered(&path)
            })
            .collect();
        let missing = discovered(&dir.path().join("missing"));
        let mut all = files.clone();
        all.insert(0, missing);
        let inputs: Vec<usize> = (0..all.len()).collect();
        let order: Vec<usize> = largest_first(&all, inputs, |_| None)
            .into_iter()
            .map(|(_, i)| i)
            .collect();
        // b(300) e(50) a(10) c(10), then the unreadable file and the empty one in discovery order.
        assert_eq!(order, vec![2, 5, 1, 3, 0, 4]);
    }

    /// A caller that already stat'ed the file (the fast path) supplies the size, so the
    /// queue orders by it instead of stat'ing the file again. Nonexistent paths prove the
    /// point: a stat here would see size 0 for both and keep discovery order.
    #[test]
    fn a_supplied_size_orders_the_queue_without_restating_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let absent: Vec<DiscoveredFile> = ["small", "large"]
            .iter()
            .map(|name| discovered(&dir.path().join(name)))
            .collect();
        let inputs = vec![(0usize, Some(10u64)), (1usize, Some(900u64))];
        let order: Vec<usize> = largest_first(&absent, inputs, |sized| sized.1)
            .into_iter()
            .map(|(_, input)| input.0)
            .collect();
        assert_eq!(order, vec![1, 0], "the supplied sizes order the queue");
    }

    #[test]
    fn every_item_runs_exactly_once() {
        let mut seen = run_each((0..1000).collect(), |i: u32| i);
        seen.sort_unstable();
        assert_eq!(seen, (0..1000).collect::<Vec<_>>());
    }

    /// The regression: a contiguous run of costly items at the front of the
    /// list used to be folded by one worker while the rest of the pool idled.
    /// Each costly item is its own unit now, so more than one worker takes them.
    #[test]
    fn a_cluster_of_costly_items_is_shared_across_workers() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().expect("pool");
        let workers: Vec<Option<usize>> = pool.install(|| {
            run_each((0..400).collect(), |i: u32| {
                if i < 24 {
                    std::thread::sleep(Duration::from_millis(15));
                    Some(rayon::current_thread_index().expect("on a pool worker"))
                } else {
                    None
                }
            })
        });
        let distinct: HashSet<usize> = workers.into_iter().flatten().collect();
        assert!(distinct.len() >= 3, "costly items ran on {distinct:?}");
    }

    /// A rootless run's item may be taken by a worker that still holds another run's context,
    /// because that run is suspended in a nested parallel section. The item belongs to no run, so
    /// it must not be served by the other run's executor, budgets or trust mode.
    #[test]
    fn a_rootless_item_never_uses_the_context_of_the_run_that_owns_the_worker() {
        /// Clears the stop flag on the way out, so a failed assertion here cannot leave the
        /// other run's worker spinning forever.
        struct Stop<'a>(&'a AtomicBool);

        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().expect("pool");
        let other_executor: Arc<dyn ToolExecutor> = Arc::new(Canned);
        let other = Arc::new(
            poly_config::RunContext::builder(TrustMode::Unenforced)
                .tool_executor(Arc::clone(&other_executor))
                .build(),
        );
        let started = Barrier::new(2);
        let stop = AtomicBool::new(false);

        let served: Vec<bool> = std::thread::scope(|scope| {
            // A worker of the other run: its context is entered while it waits for nested work,
            // and it takes whatever the pool hands it meanwhile, as a suspended run does.
            let waiting = scope.spawn(|| {
                pool.install(|| {
                    let _other = other.enter();
                    started.wait();
                    while !stop.load(Ordering::Relaxed) {
                        rayon::yield_now();
                    }
                });
            });
            let _stop = Stop(&stop);
            let served = pool.install(|| {
                started.wait();
                assert!(
                    poly_config::RunContext::current().is_none(),
                    "the rootless run's caller pins no context"
                );
                run_each((0..128).collect::<Vec<u32>>(), |_| {
                    // Slow enough that the other worker keeps taking items while it waits.
                    std::thread::sleep(Duration::from_millis(1));
                    ToolRunConfig::current()
                        .and_then(|config| config.executor().map(|served| Arc::ptr_eq(served, &other_executor)))
                        .unwrap_or(false)
                })
            });
            stop.store(true, Ordering::Relaxed);
            waiting.join().expect("the other run's worker");
            served
        });

        assert_eq!(served.len(), 128, "every rootless item ran");
        let stolen = served.iter().filter(|served| **served).count();
        assert_eq!(
            stolen, 0,
            "{stolen} rootless items were served by the other run's executor"
        );
    }
}
