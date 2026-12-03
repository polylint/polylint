# 0084 — The Result Cache Is a Store a Host Can Replace

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0008, ADR 0044, ADR 0077, ADR 0080

## Context

The result cache was a directory handle. A run opened it from `[cache] dir` or from the checkout, and the runner reached
through the handle for two different things: the key-value part (`get` and `put` of bytes under a namespace and a
content-derived key), and the parts that only mean something on a local file system (the stat-validated verdict index,
checkout-relative path keys, `stat`, and the directory the engines keep their own data in, ADR 0080).

A library host could therefore neither keep results in memory, nor in a store shared between machines, nor switch off
the on-disk cache while supplying its own. The key space (ADR 0077) is the part that has to stay correct; where the
bytes sit should be a separate choice.

## Decision

- **`poly_cache::CacheStore` is the seam.** `get(ns, key) -> Option<Vec<u8>>`, `put(ns, key, bytes) -> Result<()>`,
  `local() -> Option<&LocalFastPath>` and `enabled() -> bool` (default `true`). It is synchronous: the runner calls it
  per file from rayon workers, and a store that wants timeouts, retries or coalescing implements them itself.
- **The local file-system part is `LocalFastPath`.** It bundles `path_key`, `file_stat`, the stat indexes, their flush
  and the store's directory. A store that returns `None` is keyed by content hash only: the runner builds no stat fast
  path, flushes nothing, and hands a project check's engine no cache directory of its own. Per-file **lint** results
  live in the stat index itself (a record's segments are the per-engine lint cache), so such a store caches formatting
  and whole-project results through `get`/`put` and re-lints every file; a store that wants warm lint runs supplies a
  `LocalFastPath`.
- **`ResultCache` is now `LocalDirStore`.** The layout, the `VERSION` sentinel, the presence index and every
  maintenance operation are unchanged, so a cache written by the previous version is read as before. `ResultCache`
  stays as an alias, so no caller has to change. `MemoryStore` is the second store: bounded by entry count,
  oldest-written evicted first, no directory, no fast path.
- **A run takes its store from `RunOptions::cache_store`.** With none, the run opens the local store as before. A
  supplied store is used unless the cache is off (`--no-cache`, `[cache] enabled = false`), in which case the run uses
  none and never calls it. The per-run container this belongs in does not exist yet, so the field sits on `RunOptions`
  and moves with the other per-run state when one does.
- **Key derivation stays outside the trait.** `CacheKey::as_str` is the portable key and a namespace is a path
  prefix or a map key; a fix to key derivation applies to every store.
- **A failed `put` is a miss that cannot be filled.** A supplied store is wrapped in `LogOnceStore`: the first failed
  `put` is logged at warn level, every failure is reported to the runner as success, so a store that always fails
  degrades to "no cache" with one log line, not one per file. A `get` that cannot answer is a miss.
- **A shared store is a trust boundary the host owns.** Cached diagnostics and edits are applied by `--fix`, and poly
  does not authenticate what a store returns. The trait documents this; a host serving entries from another machine or
  user must only serve what a poly of the same build identity wrote from inputs it trusts.
- **`poly cache` stays on the local store.** `stats`, `gc` and `clean` measure and prune the directory and say so in
  their help. `poly-hooks` and `poly-host-services` stay on the concrete `LocalDirStore`: hook results and the
  maintenance service address the directory itself, and a host-supplied store reaches them through a later change if a
  host needs it.

## Consequences

Positive:

- A host can keep a run's results in memory, share them, or have none, without touching key correctness.
- The default path is the same code with a different type behind a pointer; layout, hit rates and CLI output do not
  change.

Negative / risks:

- A call through `dyn CacheStore` per lookup. It is dwarfed by the hashing and I/O around it.
- A store without a local directory gets no engine cache, so a project check that relies on one (skif, ADR 0080) is
  slower under it.
- Two entry points reach the cache (the trait and the concrete `LocalDirStore` in `poly-hooks`), until hooks migrate.

## Alternatives considered

- **Keep `ResultCache` and add a generic parameter.** It spreads a type parameter through the runner's context structs
  for one call site that picks the store.
- **Put the stat fast path in the trait.** Every store would implement a file-system concept it cannot honour, or return
  an error where `None` already says "not here".
- **An async trait.** The callers are synchronous rayon workers; an async adapter can wrap this trait later.
