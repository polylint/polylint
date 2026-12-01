# 0083 — `--changed-since` Narrows a Run to a Revision Range

- Status: Accepted
- Date: 2026-12-01
- Related: ADR 0019, ADR 0026, ADR 0073

## Context

Much linting asks what a change introduced rather than what is wrong with the repository. Callers computed
`git diff --name-only` themselves and intersected it with poly's discovery by hand, which loses the discovery rules
(excludes, generated files, per-file ignores). The pre-push hook already computes revision ranges
(`get_changed_files`).

## Decision

- **`poly lint` and `poly fmt` take `--changed-since <rev> [--to <rev>]`.** The selection is the files changed between
  `merge-base(<rev>, <to>)` and `<to>` (default `HEAD`), computed by `poly_hooks::git::changed_since` on top of
  `get_changed_files`, and kept only if they exist in the working tree. The result is handed to the run as explicit
  paths, so discovery rules apply as they do for any named path. A rename is its new path; a deleted file is dropped.
- **Committed changes only.** Staged, unstaged and untracked edits are not in the range; the range compares commits.
  Including the working tree is a possible later addition, not part of this decision.
- **A change-scoped run is a path-scoped run.** The whole-project phase is skipped with the existing note unless
  `--workspace always`, and cross-file analysis stays off, as ADR 0026 decides for narrowed runs. Running cross-file
  analysis over the whole tree and reporting findings that touch a changed file is left open.
- **Errors, not fallbacks.** Outside a git repository, with a revision that does not resolve to a commit, or in a
  shallow clone lacking the revision or a merge base, the run exits 2 naming the cause. The two-dot fallback
  (`<rev>..<to>`) applies only to unrelated histories in a full clone, and a note says it was used. An empty range
  exits 0 with a note.
- **`--changed-since` excludes named paths** (they would otherwise need an intersection semantics nobody asked for), and
  is a CLI flag only for now; the MCP tools take explicit `paths`.

## Consequences

- Good, because a CI job can lint what a pull request changed without reimplementing discovery.
- Good, because a missing revision can never silently widen or empty a gate: the failure direction is exit 2.
- Bad, because a shallow CI checkout must fetch enough history (`fetch-depth: 0`) for the range to resolve.
- Neutral, because the document's `scope` block is not written until the document records run scope.
