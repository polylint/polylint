# 0108 — Baseline Files

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0086, ADR 0087, ADR 0089

## Context

Adopting a linter on an existing codebase means living with the findings that are already there while preventing new
ones. poly already had suppression comments and `[per-file-ignores]`, both of which change the source or the config
and lose the distinction between "known and accepted" and "new". It had no way to say "these findings are the
starting point; fail me on anything else", and no way to see what was fixed since a reference point. `--deny-skips`
and `--max-skips` gate coverage, not findings.

ADR 0087 gave every finding a `rule_id` and a content-based `fingerprint` that is stable across line moves and
identical on every machine; that is the identity a reference point needs. ADR 0086 established that machine-readable
files poly writes are versioned and carry a committed JSON Schema. This ADR adds the reference point on top.

## Decision

- **`poly baseline write [PATHS] [-o poly.baseline.json] [--update]`** runs the per-file lint tier with the same
  config, exclusions and engine selection `poly lint` uses, and records the findings. It is not the whole-project
  phase: that phase reports pass/fail, not `Diagnostic`s, so there is nothing to fingerprint.
- **`poly lint --baseline <file>`** classifies every finding against the file. Each diagnostic gains
  `baseline: "new" | "existing"`; recorded findings the run covered and no longer finds are listed under
  `fixed_since_baseline`; the document gains a `baseline` block (`file`, counts, `configs_match`, `scope_match`,
  `scope`) and `summary` gains `new`, `existing` and `fixed_since_baseline` counts. Existing findings are still
  reported, never hidden — the baseline changes the gate, not the report.
- **The gate has one grammar.** `--fail-on` decides which severities count, as before; `--baseline-fail-on new|all`
  (default `all`) decides whether existing findings count. `--baseline` alone never changes the exit code. A run that
  did not verify (exit 2) keeps priority over either gate, and the document's `verdict` is computed the same way the
  exit code is.
- **The file is a fingerprint list with human-readable context**: per finding, `fingerprint`, `path`, `rule_id`,
  `severity` and `title`; plus `configs` (the run's `ConfigFingerprint`s), `scope`, `poly_version` and
  `schema_version`. Keys are emitted in a fixed order, findings and scope are sorted, and the file ends in one
  newline, so writing the same tree twice is byte-identical.
- **Paths are relative to the baseline file's own directory**, not to the working directory. The fingerprint is
  recomputed from that directory for both the write and the comparison, and a `--baseline` run re-spells each
  diagnostic's own `fingerprint` the same way, so a finding in `results` and an entry in `fixed_since_baseline` name
  the same identity wherever poly was invoked. The stored bytes are therefore stable across machines and working
  directories.
- **A recorded finding is `fixed` only when the run confirms it.** An unmatched entry inside the run's scope, for a
  file the run did not skip or fail on, is `fixed_since_baseline`. An entry outside the run's scope, or for a file
  the run skipped or failed on, is `outside_scope` and proves nothing; it is never counted as fixed. A run over a
  larger scope than the baseline classifies the extra findings as `new`.
- **Configuration and scope mismatches are reported, not refused.** The `baseline` block carries
  `configs_match`/`scope_match` and stderr names each mismatch; the comparison still runs, because a ruleset that
  moved is a reason to look at the result, not a reason to withhold it.
- **Suppressed findings are never recorded.** Suppressions are dropped before `results` exists, so the baseline
  naturally excludes them. Their instructions live in the source or the config, which is where they belong.
- **`--fix` moves findings to `fixed_since_baseline`.** A fix rewrites the file and the run re-lints it, so a fixed
  finding is gone from `results` and its baseline entry is unmatched — the same path as a finding fixed by hand.
- **`write` refuses to replace an existing file without `--update`**, and `--update` prints how many recorded entries
  the run no longer matches (pruned). A committed baseline is not overwritten by a mistyped command.
- **The default name is never source.** `poly.baseline.json` is excluded from discovery in every run — reported as one excluded file, never a skip, so it charges no budget. That is what keeps `poly fmt` from rewriting the layout `baseline write` produced and `poly lint` from reporting a machine-written file as a finding. A baseline stored under another name is ordinary JSON; exclude it explicitly if its layout matters.
- **The shape is versioned.** `schema_version` is `1` today; the committed schema is
  `schemas/baseline.v1.schema.json`, generated from the type, checked by the same drift test as the lint and format
  documents, and printable with `poly config schema --kind baseline`. An unmatched `schema_version` is refused
  (exit 2), since the shape may not be comparable; unknown fields are ignored for forward compatibility.

### Identity and its documented consequences

The fingerprint (ADR 0087) is over the rule id, the path, the whitespace-normalised first line of the finding's span,
and the occurrence ordinal of identical findings in one file. The baseline inherits its properties, and they are the
documented behaviour of `--baseline`:

- Moving a finding to another line, or moving unrelated lines above it, keeps it `existing`.
- Editing the offending line's text makes it `new`, and the recorded entry `fixed`.
- Renaming or moving a file makes its findings `new` and its recorded entries `fixed`/`outside_scope`.
- Two findings of one rule on identical lines are told apart by the occurrence ordinal. Fixing the earlier one shifts
  the later one's ordinal, so the later finding takes the earlier one's identity: the run then reports one `existing`
  and one `fixed`, not a `new` finding.

## Consequences

- A team can adopt poly on a legacy tree, commit one file, and make "no new findings" the CI gate from the first
  commit. Existing findings stay visible in every report.
- The baseline is a plain, diff-friendly JSON file: a rule that starts reporting more findings shows up as added
  entries, a fixed one as removed entries.
- Because severity is stored but not hashed, a rule that changes severity keeps its entries; the gate still reads the
  new severity from the current run.
- A fingerprint is not a cryptographic claim about the source: two findings of the same rule with the same normalised
  line text in the same file are told apart only by their order. That is the price of stability across line moves;
  the alternative would key on line numbers, which move under unrelated edits.
- The baseline does not participate in the result cache: it is read once per run, after the cached findings are
  produced, and changes neither an engine's output nor its cache key.
