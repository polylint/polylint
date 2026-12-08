---
description: Running poly lint / poly fmt / poly metrics — --fix, --format, --exclude, --config, severity and baseline gates, exit codes, inline suppression, and the check → read-json → fix → re-check loop
name: poly-lint-and-format
license: MIT
metadata:
    author: Goldziher
    repository: https://github.com/polylint/polylint
---

<!--
AI-RULEZ :: GENERATED FILE — DO NOT EDIT
Content-Hash: blake3:26295875500298b14e55d6800a98a0fe7c658a405fc88034c2326d28197ebaf9
Source-Hash: blake3:de82109898d8cd2af04c8625b6910342370e20aeb6ba2651034e7516ac9fb0e8
Schema-Version: v1
-->

# poly Lint and Format

## Commands

- `poly lint [PATHS]…` — run the linters. poly applies no fixes without `--fix`; `--fix`
  applies autofixes (and the whole-project fix phase). `--workspace never` restricts to the
  per-file tier — and is also what makes a run read-only: without it, plain `poly lint`
  still *executes* the configured whole-project tools against the live worktree, and their
  own side effects (a refreshed lock file, a populated build or type-checker cache) are not
  poly's to control. Naming paths that **narrow** the run skips that phase by default
  (`poly lint .` names the repo root, so it does *not* narrow and the phase still runs);
  `--workspace always` opts back in, and the tools then cover the whole repository regardless of
  the named paths and of `[discovery] exclude`.
- `poly fmt [PATHS]…` — **dry run by default**: reports what would change and writes
  nothing and exits `1` when files would change. `--fix` writes changes and exits `0`;
  `--exit-nonzero-on-fix` makes a rewrite exit `1` (for a CI step that must fail on an
  unformatted tree). `--check` was removed. `poly fmt` is a pure formatter — it never runs the whole-project lint phase.
- `poly metrics [PATHS]…` — print the per-symbol metrics document (`json` by default, or `toon`):
  every function and type with `lines`, `params`, `cyclomatic` and `max_nesting`, whatever the
  quality thresholds are. It is the distribution behind the quality findings, not a gate: exit `0`
  when the document is written, `2` when it could not be. Results are cached per file.

## Flags

- `--format pretty|json|toon` — `pretty` (the default) is the colored, human-oriented
  output; `json` and the compact `toon` variant are machine-readable. `poly lint` also accepts
  `--format sarif`: one SARIF 2.1.0 log for GitHub code scanning and IDE viewers. Under
  `--format json`/`toon`, `poly lint`'s whole-project section and every note (discovery,
  skips, errors) go to stderr so stdout stays a single valid document — a machine consumer
  must check the **exit code**, not just the payload.
- `--fail-on <error|warning|info>` — the lowest severity that fails the run (exit `1`), default
  `error`. `warning` makes warnings blocking; `info` also gates info. A run that did not verify
  (exit `2`) keeps priority.
- `--max-warnings <N>` — fail (exit `1`) when more than N warning-severity findings remain.
  Independent of `--fail-on` and combinable with it: `--max-warnings 10` holds a codebase at ten
  warnings while keeping the count from growing.
- `--baseline <FILE>` / `--baseline-fail-on <new|all>` — classify findings against a baseline and
  decide whether existing ones fail the run. See [Gating and baselines](#gating-and-baselines).
- `--changed-since <REV>` / `--to <REV>` / `--report-scope files|hunks|lines` /
  `--hunk-context <N>` — process only files changed since a revision, and optionally report only
  findings in or near the changed lines. Committed changes only; the run is path-scoped, so the
  whole-project phase is skipped unless `--workspace always`. The JSON document gains a `scope`
  block (`report_scope`, `hunk_context`, `out_of_scope`) and each reported finding `in_scope: true`.
- `--unsafe-fixes` — with `--fix`, also apply fixes the engine marks unsafe (they can change what
  the code does). Without it only safe fixes apply, plus any unsafe fix an engine's own
  `unsafe_fixes` option enables.
- `--sandbox` (also `POLY_SANDBOX=1`) — no network, no subprocess, every repository treated as
  untrusted, no remote `extends`. Files only an external tool covers are skipped with reason
  `sandbox`, so they count under `--deny-skips` / `--max-skips`.
- `--timings` (also `POLY_TIMINGS=1`) — after the report, print per-phase wall time and a
  per-engine table to stderr.
- `--exclude <glob>` — skip paths on top of `.gitignore` (repeatable; merged with
  `[discovery] exclude`). Gitignore-style: a glob without a leading `/` matches a directory
  of that name at **any** depth (`e2e/**` also prunes `src/test/java/io/xberg/e2e/`), while
  a leading `/` anchors it to the config directory (`/e2e/**`). `poly doctor` warns when a
  rule matches at more than one depth.
- `--include-excluded` — check explicitly named files or directory roots even when they
  match the exclude set. Exclusions *below* an included directory stay active. Applying the
  exclude set to explicitly named paths is the default; `--set discovery.force_exclude=true`
  pins that default back on in a repo that set `[discovery] force_exclude = false`.
- `--config <path>` — point at a specific `poly.toml` (global; so are `--color`, `--offline`,
  `-q`, `-v` and `--debug`).
- `--set KEY=VALUE` — override one config key for this run, above `poly.local.toml`.
- `--offline` (global; also `POLY_OFFLINE=1`) — never use the network; `--on-missing fail|skip`
  — what a run does when an engine component it needs is not installed (`fail` exits `2`).
- `--no-cache` — bypass the blake3 content-hash result cache.
- `-j <N>` — parallelism; `--color never` — plain output; `-v`/`--verbose` — extra per-finding
  detail in `pretty` output; `-q`/`--quiet` — findings and summary only; `--debug` —
  per-engine cache hit/miss and timing, plus debug-level logs on stderr.
- `--only <ENGINE>` / `--skip <ENGINE>` — restrict the per-file tier to (or drop) engines by
  the id you configure them under (`ruff`, `oxc`, `typos`, `quality`, …); repeatable and
  comma-separated. They narrow and never enable an engine config left off, an unknown name
  exits `2`, and naming any engine skips the whole-project phase.
- Generated files are linted and formatted like any other by default. `--set discovery.generated=false`
  (or `[discovery] generated = false`) skips anything with a `DO NOT EDIT` / `@generated`
  banner; `--set discovery.generated=true` pins the default back on. A file whose header stamps a
  **content hash** over its body is different: `poly fmt` skips it and `lint --fix` will
  not rewrite it, since that would break the generator's verify step — `--fix-generated`
  opts back in.
- `--deny-skips` / `--max-skips <N>` — strict coverage. A **skipped** file is one nothing
  inspected: a path named on the command line that no engine covers (`App.csproj`), or a
  file every routed backend declined (Go-templated YAML, a hash-stamped generated file). A
  skip the caller instructed — `--only`/`--skip` narrowing an engine out, or `enabled = false`
  in config — is **not** charged against the budget, since it names itself in the report
  rather than losing coverage silently; only a poly limitation counts. Skips are always
  reported and named; these flags make a chargeable skip fail the run (exit `2`), naming
  every file it fired on. `--verbose` lists every skip in `pretty` output; `--format
  json`/`toon` carries the full set both as a top-level `skipped` array and as synthetic
  `results` entries — `summary.skipped` is the authoritative count, so read it first and use
  the set only to name the files.

## Gating and baselines

By default only **error**-severity findings fail a lint run; the on-by-default `quality` and
ast-grep rules report as warnings and leave a green pipeline green. Widen the gate without
rewriting every rule's severity:

- `--fail-on warning` (or `info`) fails on findings at or above that severity.
- `--max-warnings N` fails when the warning count exceeds N, independently of `--fail-on`.
- `--deny-skips` / `--max-skips` are checked first: a run that did not verify exits `2` under any
  gate.

To adopt poly on a tree that already has findings, record them once and gate on the delta:

```sh
poly baseline write -o poly.baseline.json           # record the per-file tier's findings
poly lint --baseline poly.baseline.json --baseline-fail-on new .
poly baseline write --update -o poly.baseline.json  # refresh; reports pruned entries
```

- `poly baseline write` runs the same config, exclusions and engine selection as `poly lint` and
  records each finding's fingerprint, rule id, path, severity and title, plus the run's config
  fingerprints and scope. It refuses to replace an existing file without `--update`.
- `--baseline` classifies each finding `baseline: "new"` or `"existing"` and lists recorded
  findings the run no longer finds under `fixed_since_baseline`. `summary` gains `new`,
  `existing` and `fixed_since_baseline`; the top-level `baseline` block adds `configs_match`,
  `scope_match` and `outside_scope`.
- `--baseline` alone changes no exit code. `--baseline-fail-on new` ignores existing findings
  when deciding exit `1` (also for `--max-warnings` and `--fail-on`); `all` is the default.
- Existing findings are always reported — the baseline changes the gate, not the report.
  Suppressed findings are never recorded. A rename makes findings new; editing the offending line
  makes the finding new and marks the recorded entry fixed.

Gate on `summary.new` (or the `baseline` block), not the exit code alone: exit `0` under
`--baseline-fail-on new` means no **new** finding crossed the gate, not that the tree is clean.

## Exit codes

- `0` — clean (no findings, no drift), or no finding crossed the configured gate.
- `1` — error-severity findings (or findings crossing `--fail-on` / `--max-warnings`), formatting
  drift in a `poly fmt` dry run (or files `poly fmt --fix --exit-nonzero-on-fix` rewrote), or a
  failing whole-project tool.
- `2` — an error (bad config, tool failure), or work the run could not verify: a missing
  path argument, a file an engine failed on — including a `poly fmt` file that could not
  reach a fixed point within its five-pass cap, now reported as an error rather than
  silently claimed as formatted — or a `--deny-skips`/`--max-skips` breach.

## Inline suppression

Silence one finding in place with a directive written in the host language's own comment
syntax:

```rust
let value = map.get(key).unwrap(); // poly: allow[unwrap-used] key is validated above
```

- `poly: allow[RULE] reason` — a comment-only line suppresses the next non-blank line; a
  trailing comment suppresses its own line.
- `poly: allow-file[RULE] reason` — suppresses the whole file wherever it appears, and is
  the only form that can suppress a diagnostic with no span.
- `[RULE]` accepts a comma-separated list, or `*` for every rule.
- **A reason is mandatory.** A directive whose text after `]` has no alphanumeric character
  does **not** suppress, and reports `lazy-ignore` instead — an empty comment cannot buy a
  bypass.
- Applied centrally in the runner, so it works for every engine (ruff, oxlint, quality,
  ast-grep, …). For a whole file or a class of files, use `[per_file_ignores]` in
  `poly.toml` instead.

## The loop

1. `poly fmt . --format json` and `poly lint . --format json` — capture drift and
   findings, checking the exit code. Add `--baseline poly.baseline.json --baseline-fail-on new`
   on a tree that already has findings.
2. Read the JSON to see exactly which files and rules are involved; `summary.new` separates
   findings that appeared since the baseline.
3. `poly fmt --fix .` then `poly lint --fix .` to apply what is auto-fixable.
4. Re-run the checks; hand-fix whatever remains (exit code back to 0).
5. `poly metrics .` when you need the full distribution behind the `quality` warnings, not just
   the values over a threshold.
