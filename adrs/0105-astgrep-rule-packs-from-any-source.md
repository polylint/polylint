# 0105 — ast-grep Rule Packs From Sources Other Than Directories

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0016, ADR 0017, ADR 0029, ADR 0077, ADR 0083

## Context

The ast-grep engine reads user rules from the directories named by `[rules] dirs`, and poly's embedded pack sits
beneath them. A host that embeds polylint can hold the same rules in another form — compiled into its own binary,
generated at start-up, or produced from an editor buffer — but has no way to hand them to a run except by writing
temporary files and pointing `[rules] dirs` at them. That loses the pack's identity in the result cache (the
directory path is the only handle) and in the report, and it is awkward when one process runs several configurations.

`RunContext` (ADR 0083) is the per-run container for state and injected services. It is the natural place for a host
to supply a rule set, because it already travels to every worker without changing the `Engine` contract.

## Decision

- **`poly_config::RulePackSource` is the injection seam.** A source is
  `Debug + Send + Sync`, and `packs()` returns `Vec<RulePack>`; a `RulePack` carries an id, complete YAML rule
  documents, and optional pack-level path-ignore globs. It is host code: no `poly.toml` key can name or construct one.
- **The run carries at most one source in its `RunContext`**, added through
  `RunContextBuilder::rule_pack_source(Arc<dyn RulePackSource>)`. The context evaluates it once and shares the answer
  (including a failure) with its clones, so a run that builds one config per language reads the host once.
- **`DirectoryRulePackSource` is the provided implementation** for a host that already holds rule directories. The
  default path — a run with no source — is poly's existing directory loading, unchanged.
- **Precedence is the directory pack's, one layer deeper.** `[rules] dirs` wins over a source pack, a source pack
  wins over the built-in pack, and a later source pack wins over an earlier one on a duplicate id. Rule selection
  (`select` / `extend_select` / `ignore`), `[per-file-ignores]` and in-source suppression apply unchanged. A rule's
  own `ignores:` and its pack's `path_ignores` are collected as the same path-exclusion defaults the built-in pack's
  rules declare, so `[per-file-ignores]` can replace them.
- **The source's packs travel in the ast-grep engine's options, and so in its cache key.** `Config` writes the packs
  and a blake3 digest of their ids and content into `rule_packs` / `rule_packs_digest`, the same mechanism that folds
  `rules_dirs` and `rules_hash` into the key today (ADR 0077). The options table is also what a component host sends
  to a downloaded ast-grep engine, so the query is the same in a bundled build and a core build. A source that fails
  is written as `rule_packs_error`; the engine reports it instead of linting with no packs.
- **Notifications of a bad pack are run errors.** An unparseable pack document fails the file (exit 2), as an
  unparseable directory rule already does; it is not silently skipped into a clean result.

## Consequences

- Good, because a host no longer writes rule files to disk to lint with its own rules, and the pack's id and content
  are visible to the cache instead of being an incidental directory path.
- Good, because no `Engine` method changes: the packs reach the engine through the `RunOptions.context` it already
  carries and the options table its config already produces.
- Good, because a run with no source is byte-identical to before; the directory loader remains the default.
- Bad, because the packs are serialized into the engine options, so a very large generated pack costs bytes in the
  config fingerprint, the component request and the cache key. The alternative — passing only an id and reading the
  content out of band — cannot work for a component, which has no in-process source.
- Bad, because a source's global `utils.yml` is not carried by a pack; a rule that references a cross-file global
  util still belongs in `[rules] dirs`. Per-rule `utils:` blocks are unaffected.
- Neutral, because the source is optional and one per run. A host that needs several independent sources returns
  several packs from one `packs()` call, in layering order.

## Alternatives considered

- **A `poly.toml` key naming a rule source.** Rejected: config cannot construct host code, and a path or URL would
  be the directory mechanism again.
- **A new field on `RunOptions`.** Rejected by ADR 0083: `RunOptions` is not `#[non_exhaustive]`, and per-run services
  belong in `RunContext`.
- **Threading a source through every `Engine` method.** Rejected for the same reason ADR 0083 rejected threading the
  run context: it changes every engine, every test and the component wire protocol.
- **Caching by pack id alone.** Rejected: a host that regenerates a pack under the same id (an editor does this on
  every keystroke) would serve stale findings. The digest is the content identity.
