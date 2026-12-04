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
  name; an unknown name is a config error. The `sidecar_restarts` key (default `0`, today's fixed
  behaviour) sets the restart budget.
- **A per-run equivalent on `RunContext`.** `ComponentIsolation` (`mode`, `overrides`,
  `sidecar_restarts`) travels in the run context and is set with
  `RunContextBuilder::component_isolation`; `RunContext::from_process().with_component_isolation(..)`
  is the direct form. A run that builds its own host reads the context's setting when it carries
  one and the root config's `[components]` otherwise, so both surfaces (CLI and MCP) share one
  policy without either synthesizing a context. A host the caller passed in keeps how it was built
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
- **A respawn replays the connection's own session.** A new child has none of the `Init` and
  `RegisterConfig` calls the old one had, so a connection replays exactly the ones it recorded on
  itself; a request that fails against a child started after the one it initialised is retried
  once, after the replay. It notices the respawn through
  `ComponentManager::sidecar_restart_count`, and the session is valid only for a child observed
  *stable across the replay*: alef respawns before it dispatches the request that found the child
  dead, so the generation counter read after an exchange is the child that answered it, and a
  replay whose exchanges land on more than one child starts over. What a child already
  acknowledged is recorded as the replay proceeds, so a replay a stop or a failure interrupts
  resumes on that child instead of sending `Init` to one that accepted it; the restart budget
  bounds the rounds. The session lock is taken with a bounded, control-aware wait, so a worker
  waiting for another's replay answers its own `Stopped` instead of blocking for the sidecar
  timeout. Config ids are per connection: no two children of one host share an id space. alef's
  own `ComponentManager::with_sidecar_session` hook is *not* used: it is manager-wide and receives
  only a `SidecarSession`, with no component id, so one setup would replay a component's `Init`
  into every other component's child — alef runs it after the first spawn of *every* stdio
  component, and the in-tree producer refuses a second `Init`.
- **A cancelled or past-deadline run stops a blocked call.** The run's `RunControl` travels in the
  `RunContext` pinned on the calling thread (ADR 0100); the host never stores one, so a host that
  serves many runs (ADR 0106) cannot carry an earlier run's cancellation into a later one. A
  controlled sidecar call is driven by a pool of at most `min(4, available_parallelism)` long-lived
  worker threads per connection, started the first time a run that can be stopped makes a call, so
  the child's protocol-2 pipelining (its `max_in_flight`, a Go sidecar's `GOMAXPROCS`) is used; the
  calling thread waits on its own reply while polling its own control every 25 ms, and a job that
  was stopped before a worker reached it answers `Stopped` without calling the child. A stop
  returns `Stopped` at once. The **child** is not stopped with the caller: it is left to the
  per-call `sidecar_timeout`, which kills and reaps it, so a child still working after a stop is
  gone within `sidecar_timeout` of the stop, not at the run's deadline — alef 0.130 exposes no
  kill handle, and this is the strongest guarantee the transport offers. A later run's shorter
  deadline therefore bounds its own wait, not a child an earlier run started. A per-run host also
  reaps the child when the run drops it. The session's `Init` is the one call not abandoned at
  all: a child that accepted it refuses it a second time, so a stopped load would leave an
  initialised child behind a slot that never finished loading.
- **The default is unchanged.** `in-process` builds no session, no worker threads and no extra
  transport, and a zero restart budget arms no replay. A run that cannot be stopped — the CLI's
  one-context-free process — calls a sidecar directly; the only cost on that path is a thread-local
  read per sidecar call to find that it has no control.
- **Isolation buys crash containment, not a security sandbox.** The child runs as the same user,
  with full filesystem and network access. It inherits only a filtered environment (alef's
  allowlist) and runs in its component cache directory; there is no uid, namespace, seccomp,
  landlock or rlimit boundary. Treat isolation as a fault boundary for native code, never as a way
  to run an untrusted component.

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
  unless the component's protocol-2 `max_in_flight` lets the transport pipeline them, and a run
  that can be stopped additionally queues them on its few worker threads.
- Bad, because a child the host fails to kill on cancellation can stay busy until the per-call
  timeout if the host outlives the run. A per-run host (the CLI's path) reaps it at run end.
- Neutral, because `kind = "sidecar"` components already ran out of process and continue to; the
  mode decides only whether a dylib-only component may fall back into the process.
- Neutral, because the result cache key does not include the isolation mode: it folds the engine,
  its version (index version plus lock digest), the resolved config and the input, not how the
  component was executed. That is sound today because the effective mode follows the component's
  kind — a sidecar always runs as a child, and a dylib-only component is refused under `process` —
  so one component never yields two execution modes. A component that ships both an executable and
  a library form would need the mode folded into `Engine::version` before it could be used either
  way.

## Confirmation

- `crates/poly-component-host/tests/isolation.rs` runs the same scripted sidecar through the
  `in-process` and `process` gates and asserts identical output for the same inputs. Both sides
  use the sidecar transport, so this proves the gate's selection and forwarding, not dylib-versus-
  executable parity; that parity is unverified until a component ships both forms.
- A body-triggered abort fails only the file in flight; the next file is served after a respawn,
  and a concurrent host completes.
- `crash_once_require_session` proves the respawned child received `Init` and `RegisterConfig`
  before its first call; `crash_on_call` proves the budget is finite and later calls stay stopped.
- `a_second_component_on_one_host_gets_its_own_session` proves a component ensured after another
  connection recorded its session is initialised with its own, not the sibling's.
- `a_child_that_dies_during_the_replay_is_replayed_again` proves a replay whose `Init` triggered a
  respawn ends on the child that answered it instead of wedging on a stale generation, and
  `an_interrupted_replay_resumes_on_the_same_child` proves a failed registration is resumed rather
  than re-initialising the child.
- `a_cancelled_run_does_not_stop_a_later_run_on_the_same_host` proves the run's control is not
  held by the host, `a_run_stopped_during_a_load_does_not_poison_the_host` proves a stop during the
  load is not recorded as the component's failure, and
  `a_waiter_for_the_session_lock_answers_its_own_control` proves a worker waiting for another run's
  replay answers its own `Stopped`.
- `a_hung_child_is_killed_at_the_runs_deadline` returns within its 15 s assertion for a 5 s
  deadline (the call polls the control every 25 ms; the bound is loose for a loaded machine), and
  `cancelling_the_run_abandons_the_hung_call` returns `Stopped::Cancelled` in under 3 s against a
  2 s sidecar timeout, i.e. without waiting for it.
- A component with no executable form is `UnavailableKind::NoExecutableForm` and an engine for it
  cannot be built.
- `tests/v2_config.rs` rejects an unknown isolation word and reads the per-component override; a
  `[components.isolation_overrides]` key naming no component is a load error.

## Alternatives considered

- **Load the library in-process but run each call on a guarded thread.** Rejected: a stack
  overflow or segfault is not a panic, and no thread boundary contains it.
- **Make process isolation the default.** Rejected: one child serializes calls and inflates
  payloads (#189, #190), and no in-tree Rust engine has an executable form yet; the default must
  stay what users already get.
- **Fall back to in-process when a component has no executable form.** Rejected: `process` is a
  request for containment; silently loading the library defeats it. `on_missing` is the explicit
  way to continue.
- **Install one session replay for the whole host on alef's `with_sidecar_session`.** Rejected:
  the hook is manager-wide and receives only a `SidecarSession`, so with two components the second
  child is sent the first one's `Init` before its own. The replay lives on the connection that
  owns the session instead.
- **Allocate config ids process-wide so one replay registry serves every child.** Rejected: it
  only worked with the host-wide replay above, and it made every child accumulate its siblings'
  registrations for the host's life. Per-connection ids and a per-connection replay keep the
  registry bounded by what one component registered.
- **A new sidecar transport in poly.** Rejected: alef owns verification, spawn, framing and
  respawn (ADR 0039); the host-side gap was the session, not the transport.
- **Wait for an alef cancellation API before shipping.** Rejected: the worker-thread abandonment
  gives a usable containment story now; the upstream kill hook can tighten cancellation later
  without a config change.
