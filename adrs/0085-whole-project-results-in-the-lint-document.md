# 0085 — Whole-Project Results in the Lint Document

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0014, ADR 0019, ADR 0059

## Context

`poly lint` runs a whole-project phase (`cargo clippy`, `cargo-deny`, hook jobs marked `workspace = true`) beside the
per-file tier. Its outcome was rendered only as a human block, on stderr under `--format json` and `toon`, and the CLI
kept a boolean. The document on stdout could show no findings and `summary.errored: 0` while the process exited 1
because a whole-project tool failed. The MCP server already serialized the same outcome as `WorkspaceReport`.

## Decision

- **`LintDocument` gains `whole_project`**, the MCP server's `WorkspaceReport` (`passed`, `fixed`, `tools`, `untrusted`,
  `notes`). One type serves the CLI document and the MCP `workspace` result. Each `WorkspaceToolReport` gains an
  optional `reason`, which the MCP result dropped before.
- **The field is an object, not a list.** A list cannot say that the phase was withheld from an untrusted repository,
  and `passed` is the value that explains exit code 1. The field is omitted when the phase did not run (disabled,
  path-scoped without `--workspace always`, engines selected, or nothing configured), so such a run serializes exactly
  as before.
- **A trust-withheld phase is present** with no tools and `untrusted` set, so it reads differently from a phase that
  did not run. It does not fail the run, as before.
- **Layering.** `poly-frontend-api`, a leaf crate holding the wire types, is now a dependency of `poly-core` and of
  `poly-workspace`; the types did not move. `poly-workspace` converts its outcome with `WorkspaceLintOutcome::to_report`.
- **Output is bounded and plain.** Each tool's output is decoded lossily, stripped of ANSI codes and cut at 64 KiB on a
  character boundary, ending in a marker that names the bytes dropped. The cap applies to the MCP result too, so both
  carry one shape. The human renderer is unchanged and applies no cap.
- **Ordering.** For `json` and `toon` the phase finishes before the document is written. Under a read-only run it
  already overlapped the per-file tier; under `--fix` it ran after the document and now runs before it. The human
  report keeps its order, and the human block still goes to stderr beside the document, so nothing a consumer read
  before disappears.
- **The exit code is unchanged.** A failing whole-project tool still exits 1; the document now shows why. The run
  verdict and its reasons are separate work, as is the output schema.

## Consequences

- A consumer reading stdout alone can tell why a run exited 1.
- `whole_project` is additive and omitted when absent; consumers that ignore unknown fields are unaffected.
- A tool's output beyond 64 KiB is lost to the document; the cap is a constant, not configuration, until a need shows.
- Tools that can emit structured output are not parsed into diagnostics; that remains out of scope.
