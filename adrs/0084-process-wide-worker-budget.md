# 0084 — A Process-Wide Worker Budget for Concurrent Runs

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0014, ADR 0073, ADR 0083

## Context

How many threads a process uses depends on how a run starts. An unrooted run uses rayon's global
pool, sized by the first caller: a later, different `jobs` is ignored. A rooted run (ADR 0073), or
one carrying a `RunContext` (ADR 0083), builds a pool of its own so every worker pins the root and
the context for its whole life — deliberately, because a shared pool would let one run's worker
steal another run's task. Nothing bounds how many of those pools are alive at once.

Rooted runs arrive concurrently from the in-process `lint` and `fmt` hooks, and from any program
that passes `RunOptions::root` or a context. N concurrent runs therefore build N pools of up to one
thread per core, each reserving its own worker stacks, on top of the subprocess engines and
sidecars they start. `RAYON_NUM_THREADS` bounds one pool, not their sum, and it is a rayon variable
rather than a poly one. `POLY_JOBS` did not exist; `-j/--jobs` was the only poly-level control.

## Decision

- **A process-wide budget of worker slots.** `poly_config::worker_budget::WorkerBudget` is a fair
  semaphore — a `Mutex<State>` and a `Condvar`, no thread of its own and no async runtime. A waiter
  takes a ticket and is served in arrival order, so a large request is not starved by smaller ones
  arriving behind it. The process has one instance, created by `process_budget` on the first ask;
  a later, smaller capacity lowers it, and slots already granted stay granted until their run ends.
- **It lives on the per-run container.** `RunContext::builder(trust).workers(n)` (ADR 0083) asks
  for the budget; a builder without it has none unless `POLY_JOBS` names one, which sizes the
  budget to that cap (see below). `RunContext` carries the `Arc<WorkerBudget>`, and a run reads it
  through `RunContext::worker_budget`. The budget is not a field of `RunOptions`.
- **A rooted run reserves before it builds its pool.** It asks for its `jobs` (rayon's default when
  unset), is granted at most the budget's capacity, sizes the pool to exactly the granted slots,
  and releases them when the run ends. With a budget of K, the live pools of concurrent rooted
  runs together never exceed K worker tasks; a run that cannot get its slots waits on the condition
  variable. Reserving before the pool exists is what makes the bound hold rather than approximate.
- **`POLY_JOBS` caps the budget and an unrooted run's request.** `effective_capacity` takes the
  smaller of the context's budget and `POLY_JOBS`; `effective_jobs` lowers `-j` to it, and treats
  an unset or zero `-j` (all logical cores) as the cap. The CLI applies both with no config
  change, and the whole-project phase receives the capped value too. A non-positive or unparseable
  value is ignored, so `POLY_JOBS=0` means no cap rather than a run that can never start.
- **A host may lend its pool instead.** `RunOptions::pool` carries an `Arc<rayon::ThreadPool>`; an
  unrooted run executes inside it with `install`.
  Sharing is safe because an unrooted run pins nothing on a worker. A run with a root or a context
  ignores it and builds its own, since the pinning needs the pool's threads for their whole lives.
- **A later unrooted run's `jobs` is honoured.** The first unrooted run sizes the global pool. A
  later run asking for a different count cannot resize it, so it gets a pool of its own sized by
  its request (after `POLY_JOBS`) instead of the request being silently ignored and debug-logged.
  With no budget and one run, the global pool and its thread count are exactly what they were.

## Consequences

- Good, because N concurrent rooted runs can no longer multiply the process's worker count; the
  operator sets one ceiling, from a context or from `POLY_JOBS`, without a config change.
- Good, because the bound is on worker tasks, which is what the per-file loop costs, and it is
  enforced by the pool a run actually executes in rather than by a global thread count.
- Bad, because a rooted run with `jobs` above the budget builds a smaller pool than it asked for;
  that is the cap working, and the alternative — letting it exceed K — defeats the budget.
- Bad, because a run waiting for slots holds no pool but does hold its caller's thread. Admission
  control on runs, as opposed to workers, is a different concern.
- Neutral, because the budget defaults to none: a single CLI run, and any caller that never asks
  for workers, behaves exactly as before.
- Neutral, because unrooted runs still share the global pool; the budget bounds the dedicated
  pools of rooted runs and of contexts.

## Not decided here

Admission control (a limit on concurrently executing runs) belongs to the run service, and
cancellation of a waiting run to the cancellation seam. Neither is part of this budget.

## Alternatives considered

- **Share one pool across rooted runs.** Rejected by ADR 0073: a worker blocked inside one run's
  task steals another run's, and every task entry point would need a guard for the run it belongs
  to.
- **Bound the sum with `RAYON_NUM_THREADS`.** Rejected: it sizes each pool, not their sum, and it
  is rayon's variable rather than poly's means of stating the process ceiling.
- **Build every rooted pool at the budget's size.** Rejected: a run that asked for one worker
  would hold K slots while using one, serialising runs that could otherwise overlap.
- **Put the budget on `RunOptions`.** Rejected with ADR 0083: `RunOptions` is not
  `#[non_exhaustive]`, so one field per seam breaks every exhaustive literal. The context is the
  per-run container.
- **Put the host pool on `RunContext`.** Rejected: `poly-config` is below `rayon` and would take
  the dependency only for a type the runner owns; `RunOptions` is where a run's execution shape
  already lives.
