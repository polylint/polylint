# 0102 — A `SourceTree` for Runs That Have No Checkout

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0019, ADR 0073, ADR 0083, ADR 0018, ADR 0020

## Context

A run reads the world directly: discovery walks the directory tree, config resolution reads
`poly.toml` from disk, and the per-file path reads bytes itself. That makes three legitimate uses
impossible without writing the content out first: linting an editor buffer that has not been saved,
linting a set of files held in memory, and tests that do not want a temporary directory. ADR 0073's
staged snapshot is the right answer when the content *is* a checkout; a virtual tree is for the
cases where no checkout exists.

The runner needs exactly three things from the world — enumerate, read, stat — and one more
question: whether a path can be handed to another process. `DiscoveredFile` lives in
`poly-core::discover`; `FileStat` lives in `poly-cache`, which `poly-core` already depends on.
`poly-config` sits *below* `poly-core` and cannot name either type, so the trait cannot live in the
per-run container of ADR 0083 (`poly_config::RunContext`).

## Decision

- **The trait lives in `poly-core::source_tree`**, where `DiscoveredFile` and `FileStat` are both
  visible:
  `list(&[PathBuf]) -> Vec<DiscoveredFile>`, `read(&Path) -> Arc<[u8]>`, `stat(&Path) -> Option<FileStat>`,
  plus `is_file(&Path)` (the config cascade asks before reading) and `has_filesystem()`.
  `FsTree` is the filesystem as every run read it; `MemTree` is a `BTreeMap<PathBuf, Arc<[u8]>>`.
- **`RunOptions` gains `source_tree: Option<Arc<dyn SourceTree>>`.** This is the one place the
  field does not go on `RunContext`: the context is the right home for policy, but the tree's type
  lives above it. A type-erased `Arc<dyn Any>` in the context would move the type error to the
  point of use, so the field goes on the run options instead, exactly as ADR 0083 permits when the
  container cannot see the type. `None` is `FsTree`.
- **The tree is pinned like the root and the context.** A run naming a tree executes on a worker
  pool of its own whose every worker has it pinned; the calling thread enters it for the config
  load and discovery. A thread with nothing pinned answers `FsTree`, so a run that names no tree is
  unchanged.
- **`poly-config` gains `ConfigSource`** — read, `is_file`, `has_git` — and threads it through the
  config cascade: each nested `poly.toml`, its sibling `poly.local.toml`, the ancestor chain and
  the local `extends` bases. `ConfigSet::build_from_tree` resolves each config directory found in
  the tree with a source over it and a resolver that resolves `extends` against the tree. The root
  document is still the caller's `configs[0]`, built with `PolyConfig::from_toml_str`.
- **In-process engines run unchanged.** They already receive `SourceFile { content }`; only the
  bytes' origin changed.
- **An engine that needs a real path declares it.** `Engine::needs_filesystem` defaults to `false`;
  `native_tool`, `catalog_tool` and hosted `ComponentEngine` return `true`. A run over a tree with
  no filesystem drops those engines from each plan *before* any file is read. A `(config,
  language)` pair that loses all its lint coverage, or whose whole format plan disappears, is
  recorded and reported per file as `NEEDS_FILESYSTEM_SKIP` ("needs a real filesystem path
  (in-memory source tree)"). The reason is not a withdrawal reason, so it is charged to
  `--deny-skips`: a mem-tree run must not look more complete than it was.
- **The whole-project phase does not run on a mem tree.** Every file a planned project check would
  have covered is reported with the same reason instead of being silently dropped.
- **A tree with no stat identity disables the fast paths.** `MemTree::stat` returns `None`, so the
  stat index, content-digest replay and batch prefill are all off; a mem-tree cache key is the
  content hash alone.
- **`FsTree` pays nothing.** The per-file read stays `std::fs::read` into the `Vec` the decoder
  consumes: `source_tree::read_bytes` reads the filesystem directly and only a mem tree's shared
  `Arc<[u8]>` is copied once into that `Vec`.
- **A writing run over a mem tree is refused**, not redirected at a real path: `lint --fix` and
  `fmt --fix` fail with a message naming ADR 0102 rather than writing through a path the tree does
  not own.

## Consequences

- Positive: a caller can lint an unsaved buffer or a file set with one `Arc<dyn SourceTree>`, no
  temporary directory and no write-back. Discovery, the config cascade and every in-process engine
  see one consistent world. The skip accounting makes the loss of subprocess-backed coverage
  visible rather than silently green.
- Negative: a mem-tree run cannot use the stat fast path, the native toolchain backends, catalog
  tools, project checks or hosted components; the report says so per file. Rewriting a mem tree is
  not supported in this milestone.
- The trait is a new public extension point in `poly-core`; adding a method with a default is
  additive, and no engine is required to implement it.

## Alternatives considered

- **A type-erased tree in `RunContext`.** Rejected: `poly-config` cannot name `SourceTree`,
  `DiscoveredFile` or `FileStat`, and `Arc<dyn Any>` would defer the downcast to every caller.
- **Materialise the tree in a temporary directory.** Rejected for this milestone: it is a real
  mechanism (and a follow-up), but it pays the write cost the issue exists to avoid and changes
  what a run reports (paths in a temp root) for a use that needs no paths at all.
- **Let mem-tree files fall through to `no lint rules`.** Rejected: the reason would blame poly for
  having no engine when the truth is that the engine needed a path the run does not have, and the
  skip would not be attributable.

## Open questions (deliberately out of scope)

- **Host hooks read siblings.** `.editorconfig`, `go.mod`, `.oxlintrc.json` and JSON schemas are
  read from the real filesystem by `poly-engine-api`'s host hooks. In-process they could read
  through the tree; a hosted component runs its own copy of the API and would need the host to
  answer those reads, which touches the component wire protocol.
- **Components.** A component engine is treated as needing the filesystem until the protocol can
  carry a virtual sibling read. This is why `ComponentEngine::needs_filesystem` is `true`.
- **`RunOptions::root`.** How a tree and a root compose (a mem tree rooted at a virtual prefix, the
  `run_root` thread-local, and the path spelling the report uses) is not decided here; the two are
  independent today, and a run that sets both enters both.
- **Fix and write-back.** Whether a mem tree should accept edits (`lint --fix` into the map) or
  expose a `write` seam is a follow-up; this milestone refuses the write instead.
- **Cache keys for a mem tree.** Content hashing alone is correct but not fast-path cached; a
  content-id-based record for a tree whose bytes do not change is follow-up work alongside #246.
