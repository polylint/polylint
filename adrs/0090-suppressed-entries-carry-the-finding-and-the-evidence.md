# 0090 — Suppressed Entries Carry the Finding and the Evidence

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0017, ADR 0028

## Context

`results` plus `suppressed` is documented as the unfiltered finding set, but a `suppressed` entry held only the path,
the optional rule code and the mechanism. Two findings with one code in a file were indistinguishable, an entry could
not say where it was suppressed, and the reason text ADR 0028 makes mandatory was reduced to a boolean by the parser
and never reached the document. An audit of who silenced what, and why, was not possible.

## Decision

- **An entry carries the finding.** The `Diagnostic` the run found is flattened into the entry (`engine`, `code`,
  `severity`, `title`, `span`, ...), not copied field by field, so the entry cannot drift from the finding. The entry
  type therefore no longer derives `PartialEq` and `Eq`, which `Diagnostic` lacks.
- **Three optional fields hold the evidence**, each omitted when absent:
  - `justification`: the directive's reason text, for inline suppressions only. The directive parser keeps the text
    (without a block comment's terminator) instead of a flag.
  - `directive_span`: the line of the `poly: allow` comment.
  - `matched`: the glob that matched, for `[per-file-ignores]` and default path exclusions. It is never reported as
    `justification`: a glob is not a reason.
- **Default path exclusions stay compact by default.** They keep `path`, `code` and `reason`, and gain the finding and
  `matched` under `--show-suppressed` (MCP `show_suppressed`). A rule's own `ignores:` can drop thousands of findings,
  and the detail would multiply every one. Inline and per-file-ignore entries always carry the detail.
- **The reason stays mandatory.** A directive without reason text still does not suppress and still reports
  `lazy-ignore` (ADR 0028). Making it optional is not decided here; if it is ever relaxed, `justification` is already
  optional in the document.
- **Not recorded:** the location of a `[per-file-ignores]` entry in `poly.toml`, so `directive_span` is set for inline
  directives only; a `fingerprint` and a stable `rule_id`, which this change leaves to the issues that introduce them
  (they will arrive through the flattened diagnostic); `fixes` of the dropped finding beyond what `Diagnostic.fix`
  already holds.

## Consequences

- A consumer can match an entry to one finding and show "suppressed at line N because ...", and a SARIF exporter has
  the text for a `justification`.
- Entries grow from three fields to about ten for inline and per-file-ignore suppressions; the opt-in keeps the
  default path exclusions as small as before.
- A run that suppressed nothing serializes exactly as before; existing keys of every entry keep their names and
  meaning, and the new ones are additive.
- Rust consumers read the code through `SuppressedDiagnostic::code()` instead of the former field.
