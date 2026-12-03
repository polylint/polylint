# 0097 — The Grammar Cache and Mirror Follow poly's Settings

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0008, ADR 0039

## Context

Components have a provisioning story: `POLY_COMPONENT_CACHE`, `POLY_COMPONENT_MIRROR`, `poly components` and
`--offline`. Tree-sitter grammars, which the tier-2 formatter and the ast-grep engine load, were provisioned by the
`tree-sitter-language-pack` crate on its own terms: a cache in the platform cache directory, outside
`POLY_CACHE_HOME`, and a manifest fetched from GitHub. poly neither set nor documented either, so a host that wanted
hermetic or mirrored installs, or every write confined to one directory, had to know another crate's environment
variables.

The pack accepts a cache base directory through `configure` and a manifest URL only through the
`TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL` environment variable. The archives it downloads are named by the manifest.

## Decision

- **The grammar cache is poly's.** Its root is `POLY_GRAMMAR_CACHE` when set, else `grammars/` in poly's cache home
  (`POLY_CACHE_HOME`, else the per-user cache directory). poly hands it to the pack through `configure` before the
  pack's first lookup, so with `POLY_CACHE_HOME` set no grammar is written outside it.
- **The root is vetted like the component cache**: created owner-only, resolved once, tightened to 0700 when it is the
  user's own and shared, refused when another user owns it or it cannot be tightened. Both caches share one
  implementation (`poly_cache::private_root`). A refused root fails every grammar lookup with the reason instead of
  falling back to the pack's default directory.
- **`POLY_GRAMMAR_MIRROR` redirects grammar downloads.** The origin of the pack's upstream manifest URL is replaced by
  the mirror base and its path kept, as `POLY_COMPONENT_MIRROR` does for components. poly applies it by setting the
  pack's manifest-URL variable once, while planning, before any worker thread runs. Offline it is not applied.
- **The mirror's manifest names its own archives.** poly cannot rewrite the archive URLs inside a manifest. A mirror
  serves a `parsers.json` whose archive URLs point at the mirror (or are `file://` paths).
- **The pack's other variables stay the pack's** and are documented as pass-through: `TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL`
  (used when no mirror is set) and `TREE_SITTER_LANGUAGE_PACK_TLS_ROOTS`. The pack's cache variable is superseded by
  poly's setting.
- **The default location changes** from the pack's platform directory to `grammars/` in poly's cache home. Existing
  downloads are not moved; the first run re-downloads once, and the old directory can be deleted.
- **`--offline` reads the configured cache.** A pre-seeded `POLY_GRAMMAR_CACHE` (or cache home) serves an offline run;
  a grammar missing from it is the existing not-cached outcome.

## Consequences

- Good, because grammars, components and results share one cache home, one ownership policy and one offline switch.
- Good, because a hermetic or mirrored host needs only `POLY_*` variables.
- Bad, because the default location changes: a one-time re-download and an orphaned old cache.
- Bad, because the mirror needs a manifest that names itself; a plain origin swap is not enough.
- Neutral, because verifying downloaded grammars against digests embedded in poly stays a separate change.

## Alternatives considered

- **Set the pack's cache environment variable instead of calling `configure`.** Rejected: it mutates the environment
  for no gain, and `configure` is the pack's supported route.
- **Construct a download manager with an explicit directory.** Rejected: poly would then replace the pack's lookup
  path (`get_language`, `has_parser`, queries) that the engines call directly.
- **A grammar-only cache variable and no cache-home default.** Rejected: it would leave the default outside
  `POLY_CACHE_HOME`, which the issue calls out.
- **Apply the mirror to archive URLs.** Not possible: the pack reads them from the manifest and offers no hook.
