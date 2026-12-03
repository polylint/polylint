# 0092 — `--report-scope` Filters Findings by Changed Lines

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0091, ADR 0026

## Context

`--changed-since` (ADR 0091) narrows which files a run lints, but engines still analyse whole files, so a changed file
reports every finding in it, including those on lines the change did not touch. Adopting a rule set on a large codebase,
or gating a change in CI, needs the findings in or near the changed lines.

## Decision

- **`poly lint --changed-since <rev> --report-scope files|hunks|lines [--hunk-context N]`.** `files` (default) is ADR
  0083's behaviour. `lines` keeps findings whose span intersects an added or modified line. `hunks` keeps findings that
  overlap a changed hunk widened by `--hunk-context` lines on each side (default 0).
- **Hunks come from `git diff -U0 --find-renames`** over `merge-base(rev, to)...to`, parsed on the new side
  (`poly_hooks::git::changed_hunks`), so a renamed, partially edited file maps through the rename to its new lines.
- **Filtering happens after the run.** The scope narrows the report, never the analysis, so rules that need the whole
  file keep their context.
- **A pure deletion** has no changed line: `lines` ignores it; `hunks` takes the line before and after it, widened by the
  context, so a finding the deletion exposed is not hidden.
- **A finding with no span is kept and marked `scope: "project"`.** Without a location nothing places it outside the change.
- **Out-of-scope findings are counted, not hidden.** The document gains a `scope` block (`report_scope`, `hunk_context`,
  `out_of_scope`) and each reported finding carries `in_scope: true`. A run whose findings are all out of scope exits 0
  with a non-zero `out_of_scope`. Only the count is kept, not the findings.
- **Misuse is an error.** `--report-scope` requires `--changed-since` and conflicts with `--fix`. `--hunk-context`
  requires `--report-scope`, and is rejected (exit 2) with `files` or `lines` instead of being ignored.
- **Not scoped:** findings of the whole-project phase (`--workspace always`), and files with no hunks (renamed only,
  binary, deleted): their located findings are out of scope.
- **The `scope` block lives in the CLI render layer.** It is not part of the `LintDocument` schema or the MCP tools, to
  keep the shared document and the component workspaces unchanged. The flags are CLI only.

## Consequences

- Good, because a CI gate can fail on findings in a change without a baseline, and a clean report cannot hide the rest.
- Good, because output without `--report-scope` is byte-for-byte unchanged.
- Bad, because a scoped run costs as much as the unscoped one: engines still analyse whole files.
- Neutral, because the field is named `in_scope`: a finding near a changed line is in scope, not necessarily introduced by the change.
