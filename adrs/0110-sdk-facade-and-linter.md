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
  available on crates.io today and will be claimed when the crate is published; it is not reserved
  yet, because reserving it means publishing, which this decision defers.

- **Its public surface is small and documented:** `Linter`, `LinterBuilder`, `LintRequest`,
  `FormatRequest`, `Error`, the result types `LintRun` / `FormatRun` and every type reachable
  through their public fields (`Diagnostic` and its `Span` / `Fix` / `Edit` / `Applicability` /
  `BaselineState`, the per-file results and errors, the skip / suppressed / degraded / discovery /
  component / timing reports and their entries), `TrustMode`, `RunControl`, `Stopped`, `CacheStore`,
  `ComponentServices`, `ToolExecutor` (`ToolInvocation` / `ToolOutput` / `ToolKind`) and
  `LinterBuilder::workers`. Everything else stays internal.

- **A re-exported type is part of the surface, fields included.** Removing or renaming a public
  field of one is a facade-breaking change, and so is adding a field to one that is not
  `#[non_exhaustive]`; either is a semver decision for the facade, not an internal refactor. The
  underlying crates stay `publish = false` and free to change only behind that boundary — modules,
  helpers and types the facade does not name. `poly-core` marks the core report types
  `#[non_exhaustive]` from 0.37 (`Diagnostic`, `Edit`, `Fix`, `SkippedFile`, `LintError`,
  `DegradedTool`, `SuppressedDiagnostic`, `Applicability`), which is what keeps an added field
  additive there; the structs not yet marked (`LintRun`, `LintResult`, `FormatResult`, and the
  discovery, component and timing reports) carry the constraint until they are. Marking every
  report struct at once would have frozen struct literals for every in-tree `poly-core` consumer in
  one change, so it is being done type by type.

- **`Linter` owns the long-lived parts** — the cache store, the component services, the tool
  executor and the worker-budget size — is `Send + Sync`, cheap to clone, and builds a fresh
  `RunContext` per call. Each call therefore runs on its own worker pool with its own policy, as a
  separate CLI invocation would.

- **Each call starts and ends at a memo boundary.** `poly_core::engines::forget_run_memos` clears
  every per-run memo — the host hooks', the tree-sitter tier's `.clang-format` lookups and
  `rustfmt`'s `Cargo.toml` editions — and advances the run epoch. The runner calls it at the start
  of a run; the facade calls the same function when the call returns, including when preparing the
  run failed, so a long-lived handle does not carry the last run's config lookups (or a shared
  component's memos) between calls. Dropping one run's memos can cost a concurrent run a lookup,
  never a different answer for an unchanged tree.

- **Requests use owned, typed inputs.** `Vec<PathBuf>`, an explicit root, an explicit config file,
  `KEY=VALUE` overrides (the same layering as `--set`), trust mode, a `RunControl`, exclude globs, an
  engine selection, `no_cache` and a job count. Nothing borrows from the caller, so a request
  outlives the call and a handle can serve many repositories.

- **`Error` is a documented `#[non_exhaustive]` enum implementing `std::error::Error::source`.**
  Classification happens where the source type still exists:

  | Variant | Classified from |
  | --- | --- |
  | `InvalidRequest` | the facade's own check for a request that cannot run: today `only` combined with `skip`, which the CLI also refuses |
  | `Config` | a config the facade loads itself that fails for any non-I/O reason, or a `toml::de::Error` anywhere in a run's chain |
  | `Paths` | the facade's own check that every named path exists — the request's explicit config file included |
  | `OutsideRoot` | the facade's own check that every named path's canonical form stays under the request's root — absolute, `..` or a symlink out of it; run after the existence check and not applied to the explicit config file |
  | `Component { id }` | a blocking entry in the finished run's `ComponentsReport` |
  | `Engine { engine, path }` | `poly_core::UnknownEngine` in a run's chain |
  | `Io` | a `std::io::Error` in a config load's or a run's chain, kept as the `source` |
  | `Stopped` | a `poly_config::Stopped` in a run's chain |
  | `Run` | everything else, with the whole chain flattened into the message and kept as `source` |

  `anyhow` never appears in the public API; a private `Cause` newtype exposes it through
  `source()`. `Error::Engine` is the plan-level engine failure — "the run could not plan an engine
  it was asked for". A **per-file** engine failure is not an `Err`: it stays in
  `LintRun::errors` / `FormatRun::errors`, as the CLI reports it, so a caller keeps the other files'
  results. No variant is produced by matching on a message. Classification depends on where the
  config is loaded: the config the facade loads itself is `Config` for any non-I/O failure, because
  the facade knows the load it asked for failed — a root `poly.toml` naming an `extends` base that
  does not exist (ADR 0020) included, even though that error carries no `toml::de::Error`. A config
  failure a run's own hierarchical resolution reaches is `Config` only when its chain carries a
  `toml::de::Error`, and `Run` otherwise.

- **A blocking component is a failed call.** A run that needed a component it could not use did not
  verify the files that component serves, so the facade returns `Error::Component` instead of a
  smaller report. `[components] on_missing = "skip"` is how a caller asks for skips instead.
  Availability is resolved as the run starts, not before it: a `write` or `fix` call can therefore
  rewrite files and then return `Error::Component`, and the error does not say which files it
  touched. No cheap pre-run probe exists — `poly_core::needs_components` answers whether any
  component is needed, not whether the needed ones are usable — so the request documentation and
  `FormatRequest::write` / `LintRequest::fix` state this rather than implying atomicity.

- **`only` and `skip` are mutually exclusive.** The CLI refuses the two flags together and the MCP
  surface refuses the same request in `poly_host_services::run::validate`; the facade refuses it in
  `Prepared::new` with `Error::InvalidRequest`, before any path check or config load. Honouring
  both would let `only(["ruff"]).skip(["ruff"])` return `Ok` over zero checked files — a green
  result that verified nothing.

- **The crate has three build shapes.** `all-engines` (the default) links every engine family
  `poly-core` carries: the dev and test shape. `--no-default-features` links none of them, leaving
  the tree-sitter generic tier and downloadable components. `--features core` is the release
  shape on every triple except the bundled musl build (`poly-core/core`: poly's own quality rules,
  ADR 0043), with every other engine a component — the shape an embedder should develop against.
  The MSRV is the workspace's `1.100`. The crate's engine-dependent integration tests are declared
  with `required-features = ["all-engines"]`; a `shape.rs` test that needs no engine runs in every
  build.

- **Publication is a follow-up, not a change in this release.** Publishing `polylint-sdk` requires
  first publishing (or renaming) its dependency chain: `poly-core`, `poly-config`, `poly-cache`,
  `poly-engine-api` and the engine family crates are all `publish = false`, and three engine crates
  are pinned git dependencies (`oxc`, `biome`, `rubyfmt`, ADR 0003), which crates.io forbids in a
  published crate. The crate name is not reserved yet — claiming it means publishing a placeholder,
  which this decision defers; the name is available and will be claimed at publication.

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
- Bad, because the report types are re-exported with their public fields, so a field removed or
  renamed — or added to a type `poly-core` has not marked `#[non_exhaustive]` — is a facade semver
  decision; the 0.37 `#[non_exhaustive]` migration removes the additive half of that constraint type
  by type.
- Bad, because that failure is only known once the run has resolved its components, so a `write` or
  `fix` call may already have rewritten files when it returns `Error::Component`, and neither that
  error nor any other names the files. The alternative — a pre-run availability probe — would have
  to repeat discovery and component resolution before every write, so the request documentation
  states the guarantee instead.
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
  separate runs, and that `poly_core::engines::memo_entries()` — the whole boundary, the
  tree-sitter tier's `.clang-format` memo included, not only the host hooks' — is zero after every
  call while a raw `poly_core` run leaves it non-zero.
- `crates/polylint-sdk/tests/shape.rs` refuses `only` combined with `skip` (lint and format), turns a
  missing explicit config into `Error::Paths`, and runs a call under a one-slot worker budget. It
  needs no engine, so it runs in every build shape.
- `crates/polylint-sdk/tests/requests.rs` proves `write` rewrites a file and `fix` applies an edit,
  and that an injected `ToolExecutor` receives the per-file call instead of a process being started.
- `crates/polylint-sdk/tests/errors.rs` produces each variant from its corresponding failure.
- `RUSTDOCFLAGS="-D missing-docs -D rustdoc::broken_intra_doc_links" cargo doc -p polylint-sdk
  --no-deps` gates the documented surface; the crate's doctests embed it end to end in the default
  `all-engines` shape.
