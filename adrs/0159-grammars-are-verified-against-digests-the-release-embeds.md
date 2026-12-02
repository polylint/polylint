# 0159 — Grammars Are Verified Against Digests the Release Embeds

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0002, ADR 0039, ADR 0015

## Context

ADR 0039 verifies a downloaded component against a signed lock embedded in the binary. Grammars are native shared
libraries loaded with `libloading` just like a component, yet they were checked against nothing poly controls:
`tree-sitter-language-pack` downloads a manifest at run time and validates the archive against the digest that
manifest supplies, so the digest and the archive come from the same server. ADR 0002 and ADR 0039 call grammars "data"
and leave them out of the lock.

The pack publishes one archive per platform (`parsers-<platform>.tar.zst`, about 25 MB) holding every grammar, and one
manifest (`parsers.json`) per pack version giving each archive's SHA-256. It does not publish a digest per library.

Where the digests come from at release time is not settled. This ADR takes the most conservative reading and
records what a different choice would change.

## Decision

- **The release embeds the pack's per-platform archive digests**, in `crates/poly-grammar/grammar-digests.json`
  (`schema_version`, `pack_version`, then `sha256` and `size` per platform key). It is a sibling of the component lock,
  not a section of it: the component lock is signed and consumed by `poly-component-host`, and changing its schema
  would couple this stage to every other lock change in flight.
- **The digests are taken from the manifest the pack published for the locked version**, by `mise run
  grammars:digests`, and nothing else. poly does not rebuild or re-host grammars, and no digest is invented from
  an archive poly downloaded itself. A test fails until the file is regenerated whenever `tree-sitter-language-pack`
  moves in `Cargo.lock`.
- **A grammar that the pack would download or has cached is loaded only after a gate passes.** The gate judges what the
  pack's cache records: the cached `manifest.json`, or, when there is none, a marker poly writes after importing an
  archive it verified. The record must name the embedded pack version and, for the host platform, the embedded digest.
  A cache that records nothing is filled by fetching the manifest through the pack (online only), checking it, and
  removing it again when it fails. Offline, a cache that records nothing is refused with the way out. The pack already
  checks the archive against its manifest, so the chain archive, manifest, release is closed. A grammar compiled into
  the binary (the pack's static table) needs no gate. A refusal is `GrammarError::Untrusted` and is permanent for the
  process.
- **`poly components status`, `sync` and `import` cover grammars.** `status` lists the tier-2 grammars the paths need
  (the languages of discovered files that have no native backend and that the pack knows) with `bundled`, `installed`,
  `missing`, `untrusted` or `unknown`; `sync` downloads the missing ones through the gate and `--offline sync` only checks
  (exit 2); `import` accepts the pack's archive when its SHA-256 is the embedded digest for the host platform, installs
  its libraries into the pack's private cache directory and writes the marker, and installs nothing otherwise.
- **The cache location is whatever the pack resolves** (`tree_sitter_language_pack::cache_dir`), so a configured
  cache directory is honoured without this code knowing it.

## Consequences

- Good, because a grammar library is no longer trusted on the strength of a digest its own download server supplies:
  a hostile manifest (including one named by the pack's manifest URL override) is refused before anything is
  downloaded, and the same holds for a swapped archive.
- Good, because an air-gapped host can be seeded with the same tooling as components, verified end to end.
- Bad, because the guarantee stops at the archive and its manifest: a library already extracted into the cache is not
  re-hashed on load, since the pack publishes no per-library digests. The cache directory is private to the user
  (the pack refuses a group- or world-writable one), which is the same boundary the component cache relies on for its
  stamp check. Per-library digests would need poly to download and hash every platform's archive at release time and
  to embed a table of roughly a hundred libraries per platform; that is a larger commitment and is left to the
  owner's decision.
- Bad, because every pack upgrade now needs `mise run grammars:digests` and a commit of the result, and a build whose
  pack version has no published manifest cannot be released.
- Neutral, because the digests are protected as the binary is, not by a signature of their own; the component lock's
  signing keys would only matter if digests were delivered separately from the binary, which this decision does not do.
