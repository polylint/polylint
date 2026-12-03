# 0083 — One Per-Run `RunContext` for Run State and Injected Services

- Status: Accepted
- Date: 2026-12-01
- Related: ADR 0059, ADR 0071, ADR 0073

## Context

Policy that shapes a run lives in process-wide statics: the trust mode (ADR 0059, "the last call wins"), offline mode
(sticky once on) and the `--set` overrides (set once, a second call ignored). For the CLI, one run per process, that is
sound. It stops fitting when one process starts many runs: `poly mcp`, an editor integration, a build tool calling
`lint_run` repeatedly, or the concurrent in-process hook runs of ADR 0071 and ADR 0073. One run cannot be offline
while another is online, choose its own trust mode, or carry its own `--set`.

Several planned seams (cancellation, a tool executor, a result cache store, an event sink) each need a per-run place
to live. `RunOptions` has many public fields and is not `#[non_exhaustive]`, so one new field per seam would break
exhaustive literals each time.

ADR 0073 decided that `Engine` methods carry no run context and that a run needing a per-run value executes on a pool
of its own whose workers have it pinned for their whole life, because a worker blocked inside one run's task steals
another run's tasks.

## Decision

- **`poly_config::RunContext` is the per-run container.** It is `#[non_exhaustive]`, cheap to clone and built through
  `RunContext::builder(trust)`; the trust mode is a required argument, so a library caller always states whether a
  repository's exec-capable keys are honoured. Later seams add private fields and builder methods, never fields of
  `RunOptions`.
- **It holds the trust mode, offline mode and `--set` override layers** (merged, a later layer winning). A builder
  context does not consult the process flags or environment: offline is off and no overrides apply unless the builder
  says so.
- **`RunContext::from_process()` snapshots today's statics** (the trust mode, `--offline` and `POLY_OFFLINE`, the
  installed overrides); `Default` is the same. The statics and their setters (`trust::set_mode`,
  `network::set_offline`, `set_run_overrides`) stay as the CLI's way to configure the process, deprecated for library
  callers in favour of a context.
- **`RunOptions` gains exactly one field, `context: Option<Arc<RunContext>>`.** `None` reads the process statics,
  as before.
- **It lives in `poly-config`**, the lowest crate that owns the state it replaces and is read by every layer above it.
- **Readers consult a thread-local first.** `trust::mode()`, `network::offline()` and `run_overrides()` answer the
  context pinned on the calling thread, else the process static. A run with a context executes on a pool of its own
  (the same one a rooted run uses) whose workers pin the context in the start handler; a caller that loads the run's
  config enters it on its own thread with `RunContext::enter`, a guard that restores the previous one and cannot leave its thread. A rooted run or context-bearing
  run asked a question before it runs (`needs_components`) answers it without any context the caller has entered, as its
  workers do; `RunContext::leave` clears the pin for that.
- **Components are unchanged.** What depends on the context is decided on the host side before a request is built, and
  reaches a component as the options it already receives.

## Consequences

- Good, because overlapping runs with different trust, offline and `--set` settings each behave by their own context,
  and `poly lint`, `poly fmt` and `poly mcp` run exactly as before.
- Good, because the later seams have one extensible place to live.
- Bad, because a run with a context cannot share the global worker pool: it builds its own, as a rooted run does.
- Neutral, because the statics remain, so a caller that never builds a context still shares the process's.

## Not decided here

The memos with their run epoch, the native-tool probes, the recipe resolver's credentials and the `poly.lock` pins
are still process-wide; moving them in is follow-up work, as are the per-run epoch on the component wire and
`RunOptions` becoming `#[non_exhaustive]`.

## Alternatives considered

- **Thread the context through every `Engine` method.** Rejected by ADR 0073: it changes every engine, every test that
  builds a `SourceFile` or an `EngineConfig`, and the component wire protocol.
- **Host it in `poly-core`.** Rejected: `poly-config` reads trust, offline and the overrides and cannot depend on
  `poly-core`.
- **Remove the statics.** Rejected: the CLI is one run per process and they are its documented configuration surface.
