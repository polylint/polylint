//! A process-wide budget of worker slots for the runs a process starts.
//!
//! A rooted run builds a worker pool of its own (ADR 0073) so every worker has the run's root
//! pinned for its whole life. Several rooted runs running at once — the concurrent in-process
//! `lint` and `fmt` hooks, or any program that gives runs a root — therefore build several pools,
//! and nothing bounds their sum. A [`WorkerBudget`] is that bound: a run reserves the slots its
//! pool will use before it builds the pool, and releases them when the run ends, so the live pools
//! together never exceed the budget.
//!
//! The semaphore is fair: a run that queued first is served first, so a small run that keeps
//! arriving cannot starve a larger one. The process has one budget, created the first time a
//! [`RunContext`](crate::RunContext) asks for workers or a run finds [`JOBS_ENV`] set; later calls
//! reuse it, and a smaller capacity lowers it from then on. `POLY_JOBS` caps it, and also caps the
//! `-j` request of an unrooted run, so the CLI honours one operator limit with no config change.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};

/// Environment variable capping the worker threads of a run.
pub const JOBS_ENV: &str = "POLY_JOBS";

/// The slots a run has reserved, released when the guard is dropped.
#[derive(Debug)]
#[must_use = "the slots stay reserved until the guard is dropped"]
pub struct WorkerSlots {
    budget: Arc<WorkerBudget>,
    slots: usize,
}

impl WorkerSlots {
    /// How many worker slots the run was granted.
    #[must_use]
    pub fn granted(&self) -> usize {
        self.slots
    }
}

impl Drop for WorkerSlots {
    fn drop(&mut self) {
        self.budget.release(self.slots);
    }
}

#[derive(Debug)]
struct State {
    capacity: usize,
    in_use: usize,
    next_ticket: u64,
    queue: VecDeque<u64>,
}

/// A fair semaphore of worker slots, shared by every run in the process.
///
/// [`WorkerBudget::new`] makes a standalone one (a host that runs its own pools); a run carrying a
/// [`RunContext`](crate::RunContext) uses the process-wide one [`process_budget`] returns.
#[derive(Debug)]
pub struct WorkerBudget {
    state: Mutex<State>,
    released: Condvar,
}

impl WorkerBudget {
    /// A budget of `capacity` slots. A zero capacity is raised to one, since a budget no run can
    /// ever acquire would hang every run instead of bounding it.
    #[must_use]
    pub fn new(capacity: usize) -> Arc<Self> {
        let capacity = capacity.max(1);
        Arc::new(Self {
            state: Mutex::new(State {
                capacity,
                in_use: 0,
                next_ticket: 0,
                queue: VecDeque::new(),
            }),
            released: Condvar::new(),
        })
    }

    /// The current capacity. It can only be lowered, by [`process_budget`] or
    /// [`WorkerBudget::cap_to`].
    #[must_use]
    pub fn capacity(&self) -> usize {
        lock(&self.state).capacity
    }

    /// Reserve `want` slots, waiting until they are free, and hand back at most the budget's
    /// capacity when `want` is larger. The guard releases them when dropped.
    ///
    /// Waiters are served in arrival order: only the front of the queue may take slots, so a large
    /// request is not starved by smaller ones arriving behind it.
    pub fn acquire(self: &Arc<Self>, want: usize) -> WorkerSlots {
        let mut state = lock(&self.state);
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.queue.push_back(ticket);
        loop {
            let slots = want.max(1).min(state.capacity);
            if state.queue.front() == Some(&ticket) && state.in_use + slots <= state.capacity {
                state.queue.pop_front();
                state.in_use += slots;
                drop(state);
                // The head left, so the waiter behind it may be grantable now and would otherwise
                // sleep until this run released its slots. The front check still decides who is
                // served, so arrival order is unchanged.
                self.released.notify_all();
                return WorkerSlots {
                    budget: Arc::clone(self),
                    slots,
                };
            }
            state = self.released.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lower the capacity for every future acquisition. Slots already held stay held until their
    /// run ends, so the grant of a live run is never revoked.
    pub fn cap_to(&self, capacity: usize) {
        let mut state = lock(&self.state);
        let capacity = capacity.max(1);
        if capacity < state.capacity {
            state.capacity = capacity;
        }
        drop(state);
        self.released.notify_all();
    }

    fn release(&self, slots: usize) {
        let mut state = lock(&self.state);
        state.in_use = state.in_use.saturating_sub(slots);
        drop(state);
        self.released.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

static PROCESS_BUDGET: OnceLock<Arc<WorkerBudget>> = OnceLock::new();

/// The process's budget, created on the first call with `capacity`; a later, smaller capacity
/// lowers it. An unchanged or larger capacity leaves it as it is: the first call is what every
/// run in the process shares.
#[must_use]
pub fn process_budget(capacity: usize) -> Arc<WorkerBudget> {
    let budget = PROCESS_BUDGET.get_or_init(|| WorkerBudget::new(capacity));
    budget.cap_to(capacity);
    Arc::clone(budget)
}

/// The budget `POLY_JOBS` asks for, or `None` when the variable is unset, zero or not a number.
#[must_use]
pub fn env_budget() -> Option<Arc<WorkerBudget>> {
    env_cap().map(process_budget)
}

/// The `-j` request a run uses once `POLY_JOBS` is applied. Without the variable the request
/// stands unchanged; with it, a request of zero or none (all logical cores) becomes the cap and a
/// larger request is lowered to it.
#[must_use]
pub fn effective_jobs(requested: Option<usize>) -> Option<usize> {
    capped_jobs(requested, env_cap())
}

fn capped_jobs(requested: Option<usize>, cap: Option<usize>) -> Option<usize> {
    let Some(cap) = cap else {
        return requested;
    };
    Some(requested.filter(|&jobs| jobs > 0).map_or(cap, |jobs| jobs.min(cap)))
}

/// The capacity a [`RunContext`](crate::RunContext) built with `explicit` gets: the explicit
/// budget, `POLY_JOBS`, or the smaller of the two. `None` means neither asked for a budget, and
/// the run keeps its pools unbounded by this process.
#[must_use]
pub fn effective_capacity(explicit: Option<usize>) -> Option<usize> {
    match (explicit.filter(|&workers| workers > 0), env_cap()) {
        (None, None) => None,
        (Some(workers), None) => Some(workers),
        (None, cap) => cap,
        (Some(workers), Some(cap)) => Some(workers.min(cap)),
    }
}

/// `POLY_JOBS` as a positive worker count.
fn env_cap() -> Option<usize> {
    std::env::var(JOBS_ENV)
        .ok()?
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|&workers| workers > 0)
}

/// Serialises the tests that set process-wide environment variables, whichever module they live
/// in: `sandbox` and this module both drive `POLY_JOBS`, and one lock per module would let them
/// overwrite each other's value.
#[cfg(test)]
pub(crate) fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    lock(&LOCK)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// Run `body` with `POLY_JOBS` set to `value`, serialised because the environment is shared by
    /// every test in this binary.
    fn with_jobs_env<R>(value: Option<&str>, body: impl FnOnce() -> R) -> R {
        let _guard = env_test_lock();
        let saved = std::env::var(JOBS_ENV).ok();
        // SAFETY: the lock above serialises every test that touches the variable.
        unsafe {
            match value {
                Some(value) => std::env::set_var(JOBS_ENV, value),
                None => std::env::remove_var(JOBS_ENV),
            }
        }
        let out = body();
        // SAFETY: as above.
        unsafe {
            match saved {
                Some(saved) => std::env::set_var(JOBS_ENV, saved),
                None => std::env::remove_var(JOBS_ENV),
            }
        }
        out
    }

    #[test]
    fn a_budget_grants_up_to_its_capacity_and_blocks_the_rest() {
        let budget = WorkerBudget::new(2);
        let first = budget.acquire(1);
        let second = budget.acquire(1);
        assert_eq!((first.granted(), second.granted()), (1, 1));

        let blocked = Arc::clone(&budget);
        let (started, started_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _slots = blocked.acquire(1);
            started.send(()).unwrap();
            done.send(()).unwrap();
        });
        started_rx
            .recv_timeout(Duration::from_millis(100))
            .expect_err("a third run cannot run while both slots are held");

        drop(first);
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("releasing a slot wakes the waiter");
        done_rx.recv_timeout(Duration::from_secs(5)).expect("run finishes");
        drop(second);
    }

    #[test]
    fn a_request_larger_than_the_budget_is_capped_to_it() {
        let budget = WorkerBudget::new(3);
        let slots = budget.acquire(10);
        assert_eq!(slots.granted(), 3);
    }

    #[test]
    fn a_zero_explicit_budget_means_no_budget_and_the_environment_caps_the_rest() {
        with_jobs_env(None, || {
            assert_eq!(effective_capacity(None), None);
            assert_eq!(effective_capacity(Some(0)), None);
            assert_eq!(effective_capacity(Some(6)), Some(6));
        });
    }

    #[test]
    fn poly_jobs_caps_the_explicit_budget_and_the_jobs_request() {
        with_jobs_env(Some("3"), || {
            assert_eq!(effective_capacity(None), Some(3));
            assert_eq!(effective_capacity(Some(8)), Some(3));
            assert_eq!(effective_capacity(Some(2)), Some(2));
            assert_eq!(effective_jobs(None), Some(3));
            assert_eq!(effective_jobs(Some(8)), Some(3));
            assert_eq!(effective_jobs(Some(2)), Some(2));
        });
    }

    #[test]
    fn without_poly_jobs_the_request_and_budget_stand_unchanged() {
        with_jobs_env(None, || {
            assert_eq!(effective_jobs(None), None);
            assert_eq!(effective_jobs(Some(5)), Some(5));
            assert_eq!(effective_capacity(Some(5)), Some(5));
        });
    }

    #[test]
    fn an_unreadable_poly_jobs_is_ignored() {
        with_jobs_env(Some("not-a-number"), || {
            assert_eq!(effective_jobs(Some(4)), Some(4));
        });
        with_jobs_env(Some("0"), || {
            assert_eq!(effective_jobs(None), None);
        });
    }
}
