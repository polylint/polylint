# 0103 — A Run's Component Host and Index Are Supported `RunContext` Services

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0083, ADR 0099

## Context

A run that needs a downloadable engine component downloads it, verifies it against the signed lock embedded in the
binary, caches it and loads it through a `poly_component_host::ComponentHost`. `poly lint` and `poly fmt` build one
host per run from that lock, so the loaded library, its initialised connection and the components inside it live and
die with the run.

A host could already be supplied, but only through `RunOptions::component_injection`, a field marked `#[doc(hidden)]`
and documented as a test seam: `ComponentInjection` carried an `Arc<ComponentHost>` and an `Arc<ComponentIndex>`
together, so a caller could hand one to a run but could not rely on it. The service layer has its own
`ComponentsProvider` for listing and installing components, which a `poly-core` caller cannot use. A process that
starts many runs over one long-lived host — `poly mcp`, an editor integration, a build tool — had no supported way to
say so, and paid a load per run.

ADR 0083 decided `RunContext` is the per-run container and that new per-run seams are private fields with builder
methods there. `poly-config` is the lowest crate, so it cannot name a type from `poly-component-host` (which depends
on `poly-config`); ADR 0099 established the typed extension for exactly that: a value a higher crate attaches to the
context with `extension_with::<T>()` and reads back with `extension::<T>()`.

## Decision

- **`poly_core::components::ComponentServices` is the supported carrier** of a run's component host and component
  index. It is built with `ComponentServices::new().with_host(..).with_index(..)` and attached to a
  `RunContext` through `RunContextComponentsExt::component_host` / `component_index` on the builder. It is
  documented public API: it is no longer `#[doc(hidden)]`, and `RunOptions::context` names it.
- **The host and the index are separate.** Either may be set alone. A run with an index and no host resolves what it
  needs from that index and builds a host from the embedded lock; a run with a host and no index resolves from the
  compiled-in index. The index says what the run needs, the host only serves it, so validation (`--only` / `--skip`),
  the pre-plan pass and the needed-component probe all read the same index.
- **The host is used as given.** The run never builds a host in its place and never calls `ComponentHost::seal` on it.
  The caller owns the host's lock, cache root, offline flag, connector and load gating. The run still applies its own
  `[components] install` / `on_missing` policy and its engine selection, because those decide what the run asks the
  host for, not how the host answers.
- **A shared host keeps its components loaded across runs.** The library, its connection and the configs registered on
  it survive between runs, and a component is downloaded and loaded once. Each run is announced to the component
  before its first request (`Request::RunBoundary`), so a component's own per-run memos are not carried into the next
  run, while the host-side memos (registered config fingerprints, batch-support answers) stay shared.
- **The services are read from `RunOptions::context`**, not from the context pinned on the calling thread, so
  `needs_components` — asked before a run starts — answers what that run will use (the rule ADR 0083 states for a
  context-bearing run).
- **With no host in the context, behaviour is unchanged**: the run builds a host from the embedded lock per run, as
  the CLI always has. The CLI is not changed by this.
- **`RunOptions::component_injection` and `ComponentInjection` are removed.** Tests and tools that supply a host or an
  index now build `ComponentServices` and carry it in a context. `poly-host-services`' `ComponentsProvider` is
  unchanged: it lists, installs and removes components for the `components.*` services and never serves an engine.

## Consequences

- Good, because an embedder can keep one component host — and its loaded libraries — across every run it starts,
  with the same isolation between two hosts that two contexts have.
- Good, because index and host are no longer a joint, hidden test-only pair: either can be replaced, and a test that
  wants a different language set no longer has to supply a host.
- Good, because default behaviour, reports and exit codes are unchanged for a caller that sets neither.
- Bad, because the host is the caller's to close over: nothing stops a caller from sharing one host across threads
  with different install policies, and the run applies whatever policy it is given on top of the host's own gating.
- Neutral, because a failed load stays remembered for the life of the host, not the run: a shared host does not retry
  a component it failed to load. Retrying failed loads is #253.

## Out of scope

- **Process isolation of components (#257).** A host still loads a dylib into the poly process; running a component
  in a child process is a separate decision.
- **Where the bytes come from (#248)** and **read-only component locations (#260)**: this ADR only decides who owns
  the host, not how it is configured or populated.
- **Retrying a failed load (#253)**, and the per-run epoch's effect on anything but the announcement.
- **A `RunContext` field typed as the host itself.** Rejected: `poly-config` cannot depend on `poly-component-host`,
  which depends on `poly-config`.

## Alternatives considered

- **Keep `ComponentInjection` and merely remove `#[doc(hidden)]`.** Rejected: a field on `RunOptions` for a per-run
  seam contradicts ADR 0083's single `context` field, and it forces a host and an index to be supplied together.
- **Put the host on `RunContext` as a named field in `poly-config`.** Rejected above: dependency cycle.
- **A trait in `poly-config` implemented by `ComponentHost`.** Rejected: the operations a run needs
  (`ensure`, `engine`, `lock_sha256`) return types from `poly-component-host` and `poly-engine-api`, so the trait
  would drag those types into `poly-config` anyway.
- **Read the services from the pinned context instead of `RunOptions::context`.** Rejected: `needs_components` runs
  before a run and would answer a question the run does not.
