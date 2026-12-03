# 0110 — `polylint-sdk`: A Documented Facade with a Long-Lived `Linter` and Typed Errors

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0072, ADR 0073, ADR 0083, ADR 0099, ADR 0103, ADR 0106

## Context

`poly-core` already exposes a usable entry point — `lint_run` / `format_run` with
`RunOptions` — and every seam an embedder needs has landed: a per-run `RunContext` carries trust,
offline mode, overrides, cancellation, a tool executor, a component host and index, and a worker
budget; a rooted run behaves like a child started in the root (ADR 0073); and the runner starts
every run at a memo boundary. What is missing is a surface an embedder can hold:

- **Every boundary answers with `anyhow::Result`.** A caller cannot tell a bad config from a missing
  component, a read failure or a cancelled run without parsing prose. `poly-host-services` classifies
  some of these for the MCP frontend, but that enum lives in the wire crate and is a frontend DTO,
  not a library error.
- **There is no handle to keep warm.** The cache store, the component host, the tool executor and
  the worker budget are each passed per call, so a long-lived host has to reassemble them for every
  run.
- **`poly-core` is not a stable surface.** It re-exports the engine registry, the report documents
  and `#[doc(hidden)]` modules, and none of the workspace crates is published.

Publishing is settled for this release: every crate stays `publish = false`. The facade is
therefore the stable *embedding* API now, with publication deferred to a follow-up.

## Decision

- **A new workspace crate, `crates/polylint-sdk`** (package `polylint-sdk`, lib `polylint_sdk`), is
  the supported embedding surface. It is `publish = false` like every workspace crate. The name is
  free on crates.io and is reserved there for the eventual publication.

- **Its public surface is small and documented:** `Linter`, `LinterBuilder`, `LintRequest`,
  `FormatRequest`, `Error`, the result types `LintRun` / `FormatRun`, `TrustMode`, `RunControl`,
  `Stopped`, `CacheStore`, `ComponentServices`, `ToolExecutor` (`ToolInvocation` / `ToolOutput`)
  and `WorkerBudget` / `WorkerSlots`. Everything else stays internal; the underlying crates remain
  free to change.

- **`Linter` owns the long-lived parts** — the cache store, the component services, the tool
  executor and the worker-budget size — is `Send + Sync`, cheap to clone, and builds a fresh
  `RunContext` per call. Each call therefore runs on its own worker pool with its own policy, as a
  separate CLI invocation would.

- **Each call starts and ends at a memo boundary.** `poly_core` clears the per-run memos at the
  start of a run, which is enough for one run per process; the facade also clears them when the call
  returns, so a long-lived handle does not carry the last run's config lookups (or a shared
  component's memos) between calls. Dropping one run's memos can cost a concurrent run a lookup, never
  a different answer for an unchanged tree.

- **Requests use owned, typed inputs.** `Vec<PathBuf>`, an explicit root, an explicit config file,
  `KEY=VALUE` overrides (the same layering as `--set`), trust mode, a `RunControl`, exclude globs, an
  engine selection, `no_cache` and a job count. Nothing borrows from the caller, so a request
  outlives the call and a handle can serve many repositories.

- **`Error` is a documented `#[non_exhaustive]` enum implementing `std::error::Error::source`.**
  Classification happens where the source type still exists:

  | Variant | Classified from |
  | --- | --- |
  | `Config` | a config load failure that is not I/O, or a `toml::de::Error` anywhere in a run's chain |
  | `Paths` | the facade's own check that every named path exists |
  | `Component { id }` | a blocking entry in the finished run's `ComponentsReport` |
  | `Engine { engine, path }` | `poly_core::UnknownEngine` (added for this) or `poly_core::EngineSourceError` in a run's chain |
  | `Io` | a `std::io::Error` in a config load's or a run's chain |
  | `Stopped` | a `poly_config::Stopped` in a run's chain |
  | `Run` | everything else, with the whole chain flattened into the message and kept as `source` |

  `anyhow` never appears in the public API; a private `Cause` newtype exposes it through
  `source()`. `Error::Engine` is the plan-level engine failure — "the run could not plan an engine
  it was asked for". A **per-file** engine failure is not an `Err`: it stays in
  `LintRun::errors` / `FormatRun::errors`, as the CLI reports it, so a caller keeps the other files'
  results. No variant is produced by matching on a message.

- **A blocking component is a failed call.** A run that needed a component it could not use did not
  verify the files that component serves, so the facade returns `Error::Component` instead of a
  smaller report. `[components] on_missing = "skip"` is how a caller asks for skips instead.

- **The crate's `all-engines` feature is on by default**, matching the dev and test shape; a
  `--no-default-features` build is the released core shape, where outside engines are downloadable
  components. The MSRV is the workspace's `1.100`.

- **Publication is a follow-up, not a change in this release.** Publishing `polylint-sdk` requires
  first publishing (or renaming) its dependency chain: `poly-core`, `poly-config`, `poly-cache`,
  `poly-engine-api` and the engine family crates are all `publish = false`, and three engine crates
  are pinned git dependencies (`oxc`, `biome`, `rubyfmt`, ADR 0003), which crates.io forbids in a
  published crate. The crate name is reserved so the eventual release keeps it.

- **Semver is checked against a published baseline, which does not exist yet.** The
  `mise run check:semver-sdk` task runs `cargo-semver-checks -p polylint-sdk` against
  `SDK_SEMVER_BASELINE` and refuses to report a pass without one. It is deliberately not a CI gate:
  a check that cannot compare against anything must not turn green.

## Consequences

- Good, because an embedder gets one documented API, matchable errors and a handle it can keep for
  the life of its process, without depending on `poly-core` internals.
- Good, because the facade adds no behaviour: the differential tests compare its runs against
  `poly_core::lint_run` / `format_run` field for field.
- Good, because each call is isolated like a process, which is what lets a server or editor run
  many repositories from one handle.
- Bad, because clearing memos at the end of a call is a process-wide operation shared with
  concurrent runs: it never changes a result, but an overlapping run may re-read a config it had
  already memoised.
- Bad, because `Error::Engine` covers plan-level failures only; a caller that wants a per-file engine
  failure to fail its own operation must inspect the run's `errors` itself. Making that an `Err`
  would discard the results of every other file.
- Bad, because a blocking component turns the call into an `Err`, so the caller does not receive the
  partial run either. A caller that wants the files poly could check sets
  `[components] on_missing = "skip"` and reads the skips instead.
- Neutral, because the crate is unpublished: the surface is stable by decision and documented as
  such, but `cargo-semver-checks` cannot enforce it until a baseline exists.

## Alternatives considered

- **Publish `poly-core` and call that the API.** Rejected: its surface includes the engine registry,
  the report documents and `#[doc(hidden)]` modules, it answers with `anyhow`, and it names the
  per-call plumbing the facade exists to own.
- **Reuse `poly-host-services` as the facade.** Rejected: it is the MCP frontend's service layer, it
  carries wire DTOs, and it resolves configs through process-wide state caches the facade must not
  inherit.
- **Turn per-file engine failures into `Err(Error::Engine)`.** Rejected: the run's results are the
  answer, and one unparseable file would otherwise discard every other file's findings.
- **Classify errors by matching their text.** Rejected: it is exactly the failure mode the issue
  names. Typed sources are used where they exist, and the rest stays in `Error::Run` until a lower
  layer can name it.
- **Gate CI on `cargo-semver-checks` now.** Rejected: with no published baseline the check either
  fails on nothing or passes on nothing; the task states which and stops.

## Confirmation

- `crates/polylint-sdk/tests/differential.rs` asserts the facade's lint and format runs equal
  `poly_core::lint_run` / `format_run` on the same fixtures.
- `crates/polylint-sdk/tests/reuse.rs` asserts sequential and concurrent calls on one handle match
  separate runs, and that `host_hooks::memo_entries()` is zero after every call while a raw
  `poly_core` run leaves it non-zero.
- `crates/polylint-sdk/tests/errors.rs` produces each variant from its corresponding failure.
- `RUSTDOCFLAGS="-D missing-docs -D rustdoc::broken_intra_doc_links" cargo doc -p polylint-sdk
  --no-deps` gates the documented surface; the crate's doctests embed it end to end.
