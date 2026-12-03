# 0104 — Per-Run Engine Sources

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0059, ADR 0072, ADR 0083

## Context

A program that embeds poly cannot add an engine to a run through a supported, per-run API. Engines enter through
`register_engine_provider`, an `fn(&Language) -> Vec<Box<dyn Engine>>` function pointer: it cannot carry state, it
lives in a process-wide `OnceLock` where the first registration wins, and it is refused once the process-wide
`engine_versions()` table is built. It exists for a bundled binary linking engines `poly-core` does not carry, and it
is documented as such.

Two consequences followed. First, a host that wants a project-specific check as an engine has to fork or patch the
registry. Second, the only other way in was a `#[doc(hidden)]` test seam for project engines, behind a process-global
mutex, so an unsupported path was the one exercised by the in-tree tests.

ADR 0083 already gave a run a container for per-run state (`poly_config::RunContext`), explicitly including "injected
services" as a future seam. This record decides how an engine is one.

## Decision

- **An engine source is a per-run trait object.** `poly_engine_api::EngineSource` carries state, is `Debug + Send +
  Sync`, and answers:

  ```rust
  fn identity(&self) -> &str;
  fn engines_for(&self, language: &Language) -> Vec<Arc<dyn Engine>>;
  ```

  `identity` changes whenever the engines the source returns would behave differently.

- **It is attached to one run through `RunContext`.** `poly-config` sits below `poly-engine-api` and cannot name an
  engine, so `RunContext` stores per-run **services** type-erased, one slot per concrete type, read back with
  `RunContext::service::<T>()`. That is the same one-value-per-type slot the context already keeps for the
  extensions a higher layer composes; a service is the form for a type the attaching layer owns whole.
  `poly-engine-api` supplies `EngineSources` (the concrete service) and the
  `EngineSourceBuilder` extension trait that gives `RunContextBuilder` its `engine_source` / `engine_sources`
  methods. The run's planner reads the sources from `RunOptions::context`.

- **Sources are layered over the built-in registry for that run only.** The source engines go through the same merge
  as component and provider engines (a contributed formatter displaces the tier-2 reindenter). The built-in registry,
  `poly.toml`'s schema and `engine_versions()` are unchanged: a source engine is not a registry backend.

- **A name collision is an error at plan time.** If a source returns an engine whose `Engine::name` a built-in,
  component, or earlier source already plans for the same language, planning fails with `EngineSourceError`, naming
  the engine, the language, the source and what already held the name. It is never a silent override: the
  `[<kind>.<lang>.<engine>]` config table, the severity remap and the cache id are keyed by name alone.

- **The source identity is part of the cache key.** An engine's key already folds in its name and `Engine::version()`;
  for a source-contributed engine it also folds in `EngineSource::identity()`, both for lint (the stat-index plan key
  and the result cache) and for the whole-project phase. Two hosts that register an engine of one name and version
  with different behaviour therefore never share an entry.

- **`register_engine_provider` stays, and becomes one such source.** The bundled provider is resolved as an
  `EngineSource` through the same merge and collision rule, so the two ways of adding engines cannot drift. Its
  identity is not folded into a cache key: its engines are part of what the binary is, which the build identity already
  covers. A collision there is a defect in the linked binary, so it is asserted in development and the built-in engines
  win in a release build, where there is no caller to hand an error to.

- **The test seam is removed.** `with_extra_project_engines` and its process-global statics are deleted; the in-tree
  tests that used it attach an `EngineSource` to a `RunContext` instead, and one of them scans the crate so the seam
  cannot return.

- **Trust is unchanged.** An engine supplied this way runs in process with the host's full access — the trust the host
  already extends to any code it links. It is reachable only from the host's code, never named in `poly.toml`, so
  ADR 0059's model (a repository may not switch on code the host linked) stays intact.

- **The supported `Engine` subset is documented.** `name`, `version`, `capabilities`, `lint` and `format` are what a
  host engine implements; the cache-input methods, `skip_reason` and the planner facets (`Batching`,
  `ProjectAnalysis`, `PlanPolicy`, `CatalogTakeover`) stay internal, so their defaults and signatures may change
  without notice. A compatibility promise for the data types an engine returns (`Diagnostic`, `Edit`, `Span`) waits
  until those types' own stability work lands (#263), which is why they are `#[non_exhaustive]` now.

## Consequences

- Good, because a host adds an engine to a run without forking poly, and two runs in one process cannot see each
  other's engines.
- Good, because a collision is loud: the alternative silently gives two backends one config table and one cache id.
- Good, because the cache key tells two sources of one engine name apart, so a host that changes an engine's behaviour
  without changing its version is not served a stale answer.
- Bad, because the service is read back by a downcast on the context's type-erased slot rather than from a typed
  field. A malformed service (a host storing the wrong type) answers `None`, exactly as an unattached service does.
- Neutral, because the bundled provider path now shares the per-run merge and collision code, and a provider collision
  is dropped with a warning instead of being a `debug_assert!` only.

## Alternatives considered

- **A second function-pointer registry, keyed by process.** Rejected: it keeps state out of the source and
  registration global, which is the problem.
- **Thread the sources through `RunOptions`.** Rejected: `RunContext` is the per-run container ADR 0083 decided on, and
  a second field would duplicate what the services slot gives every later seam.
- **Set the sources as a process thread-local directly.** Rejected: a thread-local has no lifetime, so a run that
  forgets to clear it leaks its engines into the next; the context is owned by the run and dropped with it.
- **Let a source override a built-in of the same name.** Rejected: name is the config table, the severity remap and
  the cache id. An override would silently change all three; an explicit error lets the host rename its engine.
- **Define `EngineSource` in `poly-config`.** Rejected: `poly-config` cannot depend on `poly-engine-api` (it depends
  the other way), and moving `RunContext` up would recreate the cycle ADR 0083 already rejected.
