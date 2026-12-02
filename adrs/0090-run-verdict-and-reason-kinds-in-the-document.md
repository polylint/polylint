# 0090 — Run Verdict and Reason Kinds in the Document

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0030, ADR 0075

## Context

A run's outcome was spread over three places, and only some were machine-readable. The verdict (`Clean`, `Findings`,
`NotVerified` with prose reasons) lived in `poly-host-services` and reached the CLI as an exit code and the MCP
server as `isError`, but not the document. Exit `2` hid whether there were findings too. Skip, degraded-tool and
error reasons were free text, so a consumer that classified them matched message prefixes. A CI system consuming the
JSON had to reproduce the verdict logic and parse prose to learn why a run was not verified.

## Decision

- **The document carries `verdict: {status, findings, reasons}`.** `status` is `clean`, `findings` or
  `not_verified`, the outcome the exit code reports for a run whose exit code depends only on the run. `findings` is
  true when the run has an error-severity lint finding or formatting drift, the same threshold the exit code uses,
  also under `not_verified`; warning-severity findings alone leave it false. Each reason has a closed `kind`, the
  `detail` the CLI prints and an optional `count`. Reason kinds: `run_errors`, `component_missing`,
  `skips_over_budget`, `workspace_tool_failed`.
- **The document carries no exit code.** The exit code also depends on what a document cannot contain: a
  whole-project tool failing after the document is written, a serialization failure and `--fail-on`. The document
  states the verdict and the CLI maps it.
- **The verdict is computed in `poly-core`** (`report::RunVerdict`), beside the document that holds it. The
  host-services `Verdict` is a thin wrapper that keeps its API and is built from it, so the CLI exit code, the MCP
  `isError` flag and the document read one classification. The skip budget (`--deny-skips` / `--max-skips`) is an
  input of the verdict, so `LintDocument::from_run_with_budget` takes it and `from_run` means no budget. The CLI and
  the MCP server build the document with the run's budget.
- **Skips, degraded tools and errors carry a `kind` beside the unchanged text.** `SkippedFile`, `DegradedTool`,
  `LintError` and `FormatError` serialize through a view type that adds the kind, so the public structs keep their
  fields. A skip's kind is derived from its reason by one function (`SkipKind::of`) that matches the constants the
  reasons are built from; the prefixes become an implementation detail of that function and its test.
- **The skip kinds are**: `no_engine`, `filtered`, `engines_disabled`, `no_lint_rules`, `quality_only`, `generated`,
  `binary`, `file_too_large`, `lockfile`, `withdrawn`, `component_missing`, plus three the existing reasons need:
  `hash_stamped`, `invalid_utf8` and `other`. `other` covers a reason an engine or a whole-project check writes
  itself; it keeps the closed set total without inventing a kind per engine. `withdrawn` is the `--only` selection
  that leaves an engine nothing to do. Degraded tools have `missing_native_tool`; errors have `run_error`.
- **`workspace_tool_failed` is in the set and not emitted.** The document is written before the whole-project phase
  finishes, so its failure stays in the exit code and stderr. The value is reserved, so a consumer that folds the
  phase into a verdict of its own uses the schema's word.
- **`parse_error` is not in the set yet.** It joins when parse failures become skips; adding a value is an additive
  change.
- **The sets are closed and part of the document's schema.** A new value is added the way the schema policy adds any
  value, and a consumer treats an unknown kind as `other`.

## Consequences

- Good, because a consumer reads the outcome and the cause of a not-verified run instead of reproducing logic and
  parsing prose, and a run with errors and findings reports both.
- Good, because the exit code, `isError` and the document cannot classify one run differently.
- Bad, because every document gains an always-present field and every skip, degraded and error entry gains a key; a
  consumer that rejects unknown keys breaks.
- Bad, because `SkipKind::of` still keys on reason text, so a new skip reason without a constant falls into `other`
  until it gets one.
