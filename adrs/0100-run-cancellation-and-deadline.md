# 0100 — Run Cancellation and Deadline

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0071, ADR 0073, ADR 0083

## Context

A lint or format run cannot be stopped from outside. A host that needs to stop one (a client disconnect, an MCP
`cancel_task`, a request timeout, a CI job timeout, an editor discarding stale work) can only abandon the thread, which
keeps consuming CPU and can still write `--fix` edits. Subprocess tools have per-tool deadlines but nothing a caller can
trigger, and the process groups they lead sit in one process-wide registry whose only kill is `children::kill_all`,
which stops every run's children, not one run's.

## Decision

- **`RunControl` is a small handle: an atomic cancel flag, an optional deadline and the run's process groups.**
  `cancel()` is callable from any thread, `with_deadline(at)` takes an absolute `Instant` (a relative duration would
  start counting when the control is built, not when the run starts), and `check()` answers `Err(Stopped)` once the
  run should stop. Cancellation wins over the deadline. The default control never stops. It is an atomic and an
  `Instant`, not a `tokio_util::CancellationToken`, so `poly-core` stays free of an async runtime.
- **It is defined in `poly-config` and re-exported from `poly-engine-api`.** `RunContext` (ADR 0083) carries it and
  lives in `poly-config`, which cannot depend on `poly-engine-api` without a cycle. Engines, the runner and the tool
  layer still reach it through `poly-engine-api`.
- **A run only cancels if the caller passes a `RunContext` with a control** (`RunContextBuilder::control`). A run
  without a context, or with one that was given no control, never stops. `RunOptions` gains no field.
- **`Stopped` is a plain enum** (`Cancelled`, `DeadlineExceeded`, `#[non_exhaustive]`) implementing `Error`. How many
  files the run had examined travels as `FilesExamined` context on the `anyhow::Error`; both are recovered with
  `downcast_ref`. The count is context, not a variant field, so the enum stays `Copy` and comparable.
- **A stop returns `Err`, never a partial report** a consumer could read as clean. Files written before the stop stay
  written; nothing is written after it (`write_atomic` and the `--fix` apply step check first).
- **Where it is checked:** between files in the rayon loops and between phases (discovery, component install,
  per-file, project checks, whole-project settle), before every write, when the component host enters a run before a
  sidecar call, and in the `tool_run` wait loop, which polls every 25 ms beside the existing tool deadline.
- **Process groups are recorded twice: process-wide and per run.** Every tool child still enters the process-wide
  registry, so `kill_all` keeps stopping everything for the CLI's interrupt handler. When the run has a control, the
  group is also registered there, and a stop kills only `RunControl::take_groups()` through `children::kill_run`, so a
  concurrent run is untouched.
- **A host bridges an async token by calling `RunControl::cancel()`**: a guard that cancels on drop covers a `tower`
  timeout or a dropped request future, which on its own does nothing to a blocking run.

## Consequences

- Good, because a host can stop a run from any thread and the run stops within one file's processing time, killing
  only its own tool children.
- Good, because an unaware caller sees no change: the default control never stops and the output format is unchanged.
- Bad, because a stop is observed only at checkpoints: a single in-process engine call on one huge file, a project
  engine part-way through its run, and a sidecar call already in flight are not interruptible. `[discovery]
  max_file_size` and the sidecar timeout bound the worst case.
- Neutral, because the check is one atomic load per file when no deadline is set. Measured with
  `cargo bench -p poly-core --bench run_control`: **0.49 ns per checkpoint**, about 0.5 ms over a million files, against
  the file read and parse each checkpoint follows.

## Not decided here

Checks inside batch-prefill shards, and the async-host bridge of #245, which uses the `cancel()` call above.

## Alternatives considered

- **`tokio_util::CancellationToken`.** Rejected: it drags an async runtime into `poly-core`.
- **Define `RunControl` in `poly-engine-api`.** Rejected: `RunContext` lives in `poly-config`, so the crates would
  form a cycle.
- **A relative timeout.** Rejected: an absolute `Instant` composes with a host's own deadline and does not drift
  between building the control and starting the run.
- **A partial report on stop.** Rejected: a consumer could read it as a clean run (#19).
