# 0112 — A `tower::Service` Adapter for Runs in an Optional Crate

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0083, ADR 0100, ADR 0103, ADR 0110

## Context

`poly-host-services` is the shared service table behind the frontends. [`Services`](../crates/poly-host-services/src/services.rs)
is a synchronous JSON-bytes dispatcher (`ServiceCaller`), and every frontend reaches it through
that one-method trait. The MCP server calls it from `tokio::task::spawn_blocking`. The surface is
deliberately synchronous and free of an async runtime, because the pipeline is rayon-driven and
CPU-bound.

Cross-cutting concerns a long-running async host needs around a run — a request timeout, a
concurrency limit and load shedding, tracing, retries, per-caller policy — have no common
composition point. Each is either missing or a bespoke field on `Services`. Hosts already built on
tokio expect `tower::Service` and `tower::Layer`. The libraries are already in `Cargo.lock`
through `reqwest`, but the `timeout`, `limit` and `util` layers need `tower` features and tokio's
time driver, neither of which `poly-host-services` should gain.

The SDK (ADR 0110) supplies the long-lived handle the adapter needs: a `Linter` that owns the
cache store, component host, tool executor and worker budget, and a `RunControl` per call (ADR
0100). Cancellation exists, but nothing bridges a dropped future to it.

## Decision

- **A new optional crate, `crates/polylint-service`** (package `polylint-service`, lib
  `polylint_service`), is the adapter. It is `publish = false` like the rest of the workspace, and
  it is the only crate that depends on `tokio` and `tower` for this purpose. `poly-core`,
  `poly-host-services` and `polylint-sdk` stay synchronous and gain neither dependency.

- **`RunService` implements `tower::Service<RunCall>`** over the SDK's `Linter`. `RunCall` is the
  existing wire type in `poly-frontend-api`, and the reply is today's `RunReply`. The wire request
  does not name lint or format, so a service is built with `RunService::lint` or
  `RunService::format`; everything else is per call, and the service is cheap to clone.

- **`poll_ready` is always ready.** Readiness is admission control's job: a `ConcurrencyLimit`
  layer in front of the service, not a field on it. Because readiness carries no backpressure, a
  `LoadShed` layer needs that limit beneath it (`load_shed().concurrency_limit(n)`) to have a
  pending readiness to observe; directly above the adapter it never sheds. The worker budget inside
  a run stays the SDK's `LinterBuilder::workers` (ADR 0103); the two bound runs in flight and
  threads inside one run.

- **The blocking run executes through `tokio::task::spawn_blocking`** and completes the returned
  future. Starting it in `Service::call`, before the future is polled, is what lets a future dropped
  without polling still cancel a run that already began.

- **Dropping the call future cancels the run.** Each call builds a `RunControl`, puts it on the SDK
  request, and holds a guard that calls `cancel()` on drop. `tower`'s `Timeout` and a client
  disconnect therefore stop the work, which a layer cannot do to a blocking closure on its own. The
  guard is disarmed when the blocking task reports its result, so a completed call is never cancelled
  after the fact. A cancelled call has **no reply**: the future is gone, and the caller gets the
  layer's own error. The adapter neither exposes the control nor sets a deadline, so a `tower` layer
  cannot make a live call observe a stop — `Error::Stopped` is mapped for completeness, not produced
  by this adapter.

- **The request maps field for field onto the SDK's `LintRequest` / `FormatRequest`.** Paths,
  exclude, explicit config, `only` / `skip`, `no_cache`, `jobs`, `debug` and `apply` (fix / write)
  carry over. `max_skips` has no SDK request field: it is handed to the reply renderers as the
  skip budget, so the verdict matches `poly lint --max-skips`. A field with no SDK equivalent that
  would change what the run does — `workspace`, `include_excluded`, `fix_generated`,
  `show_suppressed`, `unsafe_fixes`, a non-default `install` or `on_missing` — is refused with a
  typed error instead of being dropped, so a host cannot receive a green result that verified less
  than it asked.

- **Replies are rendered by `poly-host-services`'s `lint_reply` / `format_reply`.** They are now
  public, so the adapter and `lint.run` / `format.run` share one renderer and cannot disagree about
  the document.

- **`with_workspace_guard` and `with_config_resolver` stay as they are, and the existing `Services`
  dispatcher and the MCP server are not rewritten on the adapter.** A path-checking guard has to
  look inside the request's JSON, so turning it into a layer is out of scope until the typed
  request is stable.

## Consequences

- Good, because a tokio host composes timeouts, limits, tracing and retries with the layers it
  already uses, while the synchronous crates and the released binary keep their dependency shape.
- Good, because cancellation is real: a timeout or a disconnected caller stops the run at its next
  checkpoint instead of leaving a thread consuming CPU and possibly writing `--fix` edits.
- Good, because the adapter is a mapping, not a second run implementation: the differential tests
  compare its lint and format replies with the ones built from a direct SDK call.
- Bad, because a hosted adapter must run under Tokio and, for a timeout layer, with the time
  driver enabled; a purely synchronous embedder still uses the SDK directly.
- Bad, because cancellation is cooperative: a call that times out while mutating (`apply: true`)
  can keep writing until its next checkpoint after the timeout answered, so a retry policy must not
  wrap a mutating call. `poly-mcp` awaits its blocking task for this reason; the adapter returns
  early because a `tower` timeout layer, not the adapter, decides the deadline.
- Bad, because wire options the SDK does not express are refused, so a host that needs one (for
  example the whole-project phase) cannot use the adapter for that request yet.
- Neutral, because the crate is unpublished with the rest of the workspace; the surface is stable
  by decision, as the SDK's is (ADR 0110).

## Alternatives considered

- **Put the adapter in `poly-mcp`.** Rejected: it is the MCP frontend's crate, not a reusable host
  surface, and every other Tokio host would have to depend on the MCP server to get it.
- **Make `Services` async and cancel-aware in place.** Rejected: it would pull `tokio` and `tower`
  into `poly-host-services`, the one crate the shape deliberately keeps synchronous, and rewrite
  the MCP server in the same change.
- **Add a concurrency or timeout field to `Services`.** Rejected: each new concern would become
  another field and a new bespoke policy, which is exactly what layers exist to avoid.
- **Bridge `tokio_util::CancellationToken` instead of a `RunControl` guard.** Rejected: it adds
  another async dependency to the chain and changes nothing observable; the guard over `RunControl`
  is the cancellation seam ADR 0100 already defines.
