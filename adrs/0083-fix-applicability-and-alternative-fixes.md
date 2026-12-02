# 0083 — Fix Applicability and Alternative Fixes

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0058

## Context

A `Diagnostic` carried one fix, `fix: Vec<Edit>`, applied atomically. The engine decided what was offered: the ruff
adapter kept only safe fixes (or unsafe ones when its `unsafe_fixes` option was on) and dropped display-only ones, so a
consumer could not see that an unsafe or suggested fix existed, choose to apply one for a run, or show several
alternatives. Free-form `metadata` was the only place applicability could go.

## Decision

- **`Fix { applicability, description, edits }`** with `Applicability` of `Safe`, `Unsafe` and `Suggestion`, and
  `Diagnostic.fixes: Vec<Fix>`. A finding's fixes are alternatives in preference order; a run applies at most one.
  Both types are `#[non_exhaustive]` and built through constructors.
- **`Diagnostic.fix` stays** as the edits `--fix` applies: the first safe fix, so existing readers see unchanged
  values. It is deprecated for the 0.x series. `with_fix(edits)` sets one safe fix, so an engine that never learns of
  `fixes` is reported as having one safe fix, and the one place that rewrites `fix` (`set_fix`, `clear_fixes`) keeps
  both fields consistent.
- **Selection** (`Diagnostic::applicable_edits`): `fix` when it is not empty; otherwise, under `--unsafe-fixes`, the
  first unsafe fix; never a suggestion. A safe fix wins over an unsafe one even under the flag.
- **`poly lint --fix --unsafe-fixes`** is a lint-only flag that requires `--fix`. It overrides the per-engine
  `unsafe_fixes` option for the run: it never narrows it, and without the flag the option keeps its meaning. The
  option is honoured by the adapter placing the unsafe edits in `fix` (`offer_unsafe_fix`) while the fix stays listed
  as `unsafe` in `fixes`, so a consumer is never told an unsafe fix is safe.
- **Adapters report what the tool knows.** ruff reports its safe, unsafe and display-only fixes as `safe`, `unsafe` and
  `suggestion`. What is applied is decided by the run, not the adapter, so the lint cache holds the same findings
  whatever the flag, and the flag is not part of any cache key.
- **JSON** reports `fixes` on each diagnostic (omitted when empty); the machine-readable `fix` stays.
- **Component wire:** `WireDiagnostic` gains a trailing `fixes` field with `#[serde(default)]`. The protocol version
  stays 3: a v3 component's finding, one element short, decodes with no `fixes`, and the host reads its `fix` as one
  safe fix. A component built with this field is read only by a host that has it.
- **MCP:** the `fix` tool takes `unsafe_fixes`; `check` does not, as it writes nothing.
- **Project findings** (whole-project engines) follow the same selection, committed by the same all-or-none edit
  application.
- Edit application stays atomic per fix; overlapping edits across findings keep their existing conflict handling.

## Decisions on points the issue left open

- A fix with no edits is not a fix: it is not listed and never selected.
- The flag is a `poly lint` flag, not a `poly fmt` flag, because formatting has no applicability.
- SARIF output is not part of this change; the `fixes` array is the input it will read.
- Other engines keep emitting one safe fix; none is relabelled unsafe by this change.
- Cached results written before this change carry no `fixes`; they read as they always did, and refresh when the
  file or the engine changes.

## Consequences

- Good, because editors and code-scanning UIs can show unsafe fixes and quick-fix menus, and a user can opt into unsafe
  fixes per run.
- Good, because additive: `fix` is unchanged for safe fixes, and a component that does not send `fixes` still works.
- Bad, because a diagnostic now carries its fixes twice (`fix` and the first safe entry of `fixes`) until `fix` is
  removed.
- Bad, because a new component sends a trailing field an older host rejects; components ship with the host version
  that indexes them.
