# 0087 — Stable Rule Ids and Finding Fingerprints

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0058, ADR 0072

## Context

A finding was identified by its path and span plus two free-form strings, `engine` and an optional `code`. Neither
is a rule id: engine names are unique only per language (the two `biome` engines serve CSS and GraphQL), and a
finding may have no code. Nothing identified a finding across runs either, so a consumer that tracks findings over
time, deduplicates them, links to rule documentation or exports them had nothing stable to key on, and any change of
a line number or of the message broke it. `poly rules list --all` already lists rules as `<engine>/<code>`, or
`<engine>:<language>/<code>` for an engine registered for several languages.

## Decision

`Diagnostic` gains two optional fields, omitted from JSON when empty: `rule_id` and `fingerprint`. The runner fills
both for every finding of a lint run, once, after the findings of a file are merged and ordered. Engines never
compute a fingerprint.

### Rule id

- `<engine>/<code>`, or `<engine>:<language>/<code>` when the engine **name** is registered for more than one
  language: for example `ruff/F401`, `biome:css/noDuplicateProperties`, `biome:graphql/noDuplicateFields`.
- "Registered for more than one language" is read from the registry only (the engines linked into the binary and the
  compiled component index, lint-capable engines), never from the files of a run, so an id never changes shape
  between runs. An engine registered for no particular language (a cross-cutting engine) is never qualified.
- `<language>` is the language id of the file the finding is in. A multi-language engine reporting in a file whose
  language cannot be detected is left unqualified.
- A finding with no code, or an empty one, gets `<engine>/unknown`: an id is never empty.
- An engine (or component) may set `rule_id` itself; a non-empty value is kept as is.

### Fingerprint

The fingerprint is `poly1:` followed by 32 hex digits, the first 128 bits of a blake3 hash over, each prefixed by its
length:

1. the algorithm tag `poly1`;
2. the `rule_id`;
3. the path relative to the run root (the working directory without `--root`), with `/` separators;
4. the text of the first line of the finding's span, whitespace-normalised: every run of whitespace is one space, the
   ends are trimmed. Empty when the finding has no span or the line is out of range;
5. the occurrence index: how many earlier findings of the same file, in report order, have the same `rule_id` and
   the same line text.

The inputs were chosen as the most conservative set: nothing that varies by machine, line number, column, message
text, severity or fix.

- It survives edits elsewhere in the file and moving the finding to another line, and is the same on every machine
  for the same checkout-relative path.
- It changes when the offending line's text changes (other than its whitespace), when the file is renamed or moved,
  and when the rule id changes.
- Two findings of one rule on identical lines of one file differ by the occurrence index. Fixing an earlier such
  finding shifts the index of the later ones.
- A multi-line finding is identified by its first line only; edits to its later lines do not change it.
- A fingerprint sent by a component is replaced: the value is uniform because only the runner computes it.

A change to what is hashed or how changes the algorithm tag, so a consumer can tell two generations apart.

### Wire

`WireDiagnostic` gains `rule_id` and `fingerprint` as its last two fields, both `#[serde(default)]`. The encoding is
positional (ADR 0058), and a decoder fills missing trailing fields with their defaults, so a nine-field array still
decodes. That tolerance is a decoder property, not a compatibility path: the protocol version is bumped to 4, and the
handshake compares it, so a component built against protocol 3 is rejected at load time, before the host can derive
its ids, and must be rebuilt against protocol 4. The bump is also required in the other direction: a positional
decoder cannot skip a longer trailing array, so a protocol-3 host would fail every response from a component built
against this change.

## Consequences

- Every finding of every lint run, including findings of components and project checks, has a non-empty `rule_id` and
  a `fingerprint` in the JSON and TOON documents. A run stamps each file's findings from the lines it already has: the
  content the per-file path just judged, or the lines a replayed record stored (2026-12-05), so only a file a project
  check reported on without the per-file path reading it is read for the line text.
- The ids equal the ids `poly rules list --all` prints, by construction of the shared format.
- Consumers that export findings, track them over time or link to rule documentation key on `rule_id` and
  `fingerprint`.
- The stated limits of the fingerprint are the price of stability across line moves; a stricter identity would need
  inputs (line numbers, message text) that change under unrelated edits.
