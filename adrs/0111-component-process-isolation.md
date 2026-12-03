# 0111 — Opt-In Process Isolation for Engine Components

- Status: Accepted
- Date: 2026-12-03
- Amends: ADR 0039, ADR 0045
- Related: ADR 0100, ADR 0106

## Context

An engine component is a native dynamic library loaded into the poly process (ADR 0039). That is
the right default for the CLI, where a crash ends one short-lived process. In a long-running host —
`poly mcp`, an editor integration, a program embedding polylint — an engine that overflows its
stack or crashes in native code takes the whole host and every concurrent run with it.
`engine_guard` converts panics to errors but cannot catch a stack overflow or a segfault (#208 is
an unbounded tree-sitter recursion that aborted a run). A process boundary is the only way to
contain those.

The out-of-process transport already exists for non-Rust components. A component whose index entry
says `kind = "sidecar"` is spawned as a child and spoken to over alef's framed stdio (ADR 0045,
ADR 0063). Two controls exist for it: a per-call deadline (`HostOptions::sidecar_timeout`, default
30 s) and a restart budget. The budget was fixed at `0` because alef replays no session (`Init`,
registered configs) after a respawn, so a restarted child could not serve a call (the `host.rs`
comment records this). ADR 0039 still calls the sidecar kind "reserved, not built"; ADR 0045 built
it, and this ADR extends the same carrier to components that are otherwise loaded in-process.

## Decision

- **`[components] isolation = "in-process" | "process"`**, default `in-process` (today's
  behaviour). `[components.isolation_overrides]` sets a mode per component, keyed by component
  name; an unknown name is a config error. `[components.sidecar_restarts]` sets the restart budget
  (default `0`, today's fixed behaviour).
- **A per-run equivalent on `RunContext`.** `ComponentIsolation` (`mode`, `overrides`,
  `sidecar_restarts`) travels in the run context and is set with
  `RunContextBuilder::component_isolation`; `RunContext::from_process().with_component_isolation(..)`
  is the direct form. The CLI maps `[components]` into a context when it differs from the default,
  so a run reads one policy on every surface (CLI and MCP both build options through
  `poly_host_services::run::run_options`). A host the caller passed in keeps how it was built
  (ADR 0106): the run never reconfigures it.
- **A process-isolated component must have an executable form.** Under `process`, the host runs the
  component's executable through the existing sidecar transport instead of loading its library. A
  component whose index entry is not a sidecar (every in-tree Rust engine today) has no executable
  form; it is reported as `no_executable_form` through the existing `on_missing` policy and is
  **never** silently loaded in-process. `on_missing = "fail"` (the default) fails the run;
  `on_missing = "skip"` skips its files and charges them to the skip budget. The check runs before
  any download, so a run that cannot use the component does not fetch it.
- **A crash fails the files in flight, not the host.** A child that exits mid-call fails that call.
  A later call respawns it within `sidecar_restarts`; past the budget the connection stays stopped
  and later calls report the stopped connection through the existing per-file error path. The host
  process survives, and every other component, host and concurrent run continues.
- **A respawn replays the session.** `SessionReplay` (in `poly-component-host`) records the encoded
  `Init` request and every accepted `RegisterConfig`, and installs
  `ComponentManager::with_sidecar_session`. alef replays them after each spawn and respawn, before
  dispatching host calls. Config ids are allocated process-wide rather than per connection so one
  registry is valid for every sidecar of a host: registering a config is idempotent, and a child
  receives its siblings' entries harmlessly under ids none of them reused.
- **A cancelled or past-deadline run stops a blocked call.** `HostOptions::control` carries the
  run's `RunControl`. The manager's per-call sidecar timeout is capped at the run's remaining time,
  so a child still hung at the run deadline is killed then rather than up to `sidecar_timeout`
  later. An in-flight call runs on a helper thread; a stop makes the call return
  `Stopped` at once instead of waiting for the child. On a deadline the helper is joined, so the
  manager has killed the child before the call returns; on cancellation the call returns first and
  the child is reaped by the capped timeout (or by dropping a per-run host). alef 0.130 exposes no
  kill handle, so this is the strongest guarantee the transport offers; a per-run host also reaps
  the child when the run drops it.
- **The default is unchanged.** `in-process` builds no session, no helper thread and no extra
  transport; the only added cost on that path is one enum comparison per component load.

## Consequences

- Good, because a long-running host can contain a segfault or stack overflow to the component's
  child and keep serving other files and concurrent runs.
- Good, because the option is additive config with today's behaviour as the default, and the
  crash/respawn path finally has a session replay (the missing piece ADR 0045's fixed `0` budget
  recorded).
- Bad, because **no in-tree Rust engine ships an executable form yet**. `process` therefore makes
  the Rust-backed components unavailable (`no_executable_form`) until a build produces those
  forms; the path is exercised by a test sidecar, and building executable forms is a separate
  build-tooling question (possibly with alef support). This limitation is documented in the
  components guide.
- Bad, because one child serializes calls and inflates payloads: alef's stdio transport carries
  one process per component, and the framing costs bytes in both directions (#189, #190). Process
  isolation is recommended for large trees or long-lived hosts, not as the default; it pays off
  once the transport has per-component child pools and a compact envelope.
- Bad, because a sidecar is still one child per component per host: concurrent files queue on it
  unless the component's protocol-2 `max_in_flight` lets the transport pipeline them.
- Bad, because a child the host fails to kill on cancellation can stay busy until the per-call
  timeout if the host outlives the run. A per-run host (the CLI's path) reaps it at run end.
- Neutral, because `kind = "sidecar"` components already ran out of process and continue to; the
  mode decides only whether a dylib-only component may fall back into the process.

## Confirmation

- `crates/poly-component-host/tests/isolation.rs` drives a scripted sidecar in both modes and
  asserts identical output for the same inputs.
- A body-triggered abort fails only the file in flight; the next file is served after a respawn,
  and a concurrent host completes.
- `crash_once_require_session` proves the respawned child received `Init` and `RegisterConfig`
  before its first call; `crash_at_3` proves the budget is finite and later calls stay stopped.
- A hung child under a run deadline returns in under three seconds, and a cancelled run's call
  returns `Stopped::Cancelled` without waiting for the sidecar timeout.
- A component with no executable form is `UnavailableKind::NoExecutableForm` and an engine for it
  cannot be built.
- `tests/v2_config.rs` rejects an unknown isolation word and reads the per-component override.

## Alternatives considered

- **Load the library in-process but run each call on a guarded thread.** Rejected: a stack
  overflow or segfault is not a panic, and no thread boundary contains it.
- **Make process isolation the default.** Rejected: one child serializes calls and inflates
  payloads (#189, #190), and no in-tree Rust engine has an executable form yet; the default must
  stay what users already get.
- **Fall back to in-process when a component has no executable form.** Rejected: `process` is a
  request for containment; silently loading the library defeats it. `on_missing` is the explicit
  way to continue.
- **Per-connection config ids with a per-component replay registry.** Rejected: alef's session
  setup receives only a `SidecarSession`, not the component id, and ids would collide across
  components. A process-wide id space lets one registry serve every child.
- **A new sidecar transport in poly.** Rejected: alef owns verification, spawn, framing and
  respawn (ADR 0039); the host-side gap was the session, not the transport.
- **Wait for an alef cancellation API before shipping.** Rejected: the deadline cap and the
  helper-thread abandonment give a usable containment story now; the upstream kill hook can
  tighten cancellation later without a config change.
