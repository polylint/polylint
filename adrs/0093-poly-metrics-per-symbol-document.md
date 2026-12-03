# 0093 — `poly metrics`: A Per-Symbol Metrics Document

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0027, ADR 0053, ADR 0057

## Context

The quality rules (ADR 0027) report a measurement only when it crosses a threshold, and findings carry the measured
value in their `metadata`. A consumer that wants the distribution (every function's length, parameters, nesting and
complexity, whatever the thresholds) cannot get it from lint: everything under the thresholds is discarded.

## Decision

- **`poly metrics [PATHS]` prints one document** of every analysed file:
  `{schema_version, poly_version, files: [{path, language, lines, symbols?}], skipped?, errors?}`. A symbol is
  `{name, kind, span, lines, params?, cyclomatic?, max_nesting?}`. It is a command of its own, not a flag of
  `poly lint`, so lint output and speed are unchanged.
- **One implementation.** `quality::measure` takes the symbols and their `lines` and `params` from the definitions the
  lint rules use, and `cyclomatic` and `max_nesting` from the same two walks, run over every function-like scope
  instead of the ones over a threshold. A number in the document is the number a finding carries. The lint path keeps
  its thresholded walks: the measuring mode of the nesting walk is an `Option` that lint leaves off, and the
  complexity walk only keeps findings above its threshold.
- **Thresholds, switches and deferrals do not apply.** A function a lint rule defers to ruff or oxlint (Python
  complexity and parameters, JavaScript nesting) is measured like any other, and `[lint.quality] enabled = false` does
  not empty the document. Only `max_parse_bytes` is honoured, since it bounds the cost of a parse.
- **Closed vocabularies.** `kind` is `function` or `type`; a method, a closure and a lambda are `function`, as they are
  for `function-too-long`. A function nothing names is called `<anonymous>`. `unit` names are those of the findings.
- **Honest absence.** A language with neither a definitions query nor a construct table, and a file over
  `max_parse_bytes`, has `lines` only (no `symbols`). A field that cannot be measured for a symbol is omitted, not
  zero: `params` for a type, for an anonymous function and for a signature without a locatable parameter list;
  `cyclomatic` and `max_nesting` for a type and for a grammar without a construct table.
- **Symbols are every function-like scope and every definition**, in source order, outermost first. Code outside any
  function (module-level statements) belongs to no symbol and is not measured, as for the lint rules.
- **Versioned and schema-checked.** The document carries `schema_version` (1) and `poly_version`, and its shape is the
  committed `schemas/metrics-document.v1.schema.json`, embedded in the binary; a test holds the output to it. Additive
  changes keep the version; a removed or retyped field bumps it and adds a `v<N>` file.
- **Cached per file** in the lint namespace of the result cache, under its own entry id, keyed by content, language and
  base name, the quality engine version and `max_parse_bytes`. An unchanged file costs one read and one hash, not a
  parse. `--no-cache` and `[cache] enabled = false` apply.
- **Output** is JSON (the default) or TOON. Files nothing was measured on (binary, lock files, over the size limit,
  generated when `[discovery] generated = false`) are listed in `skipped` with the reason; a file that cannot be read is
  in `errors` and makes the run exit `2`.
- **CLI only.** The MCP server does not expose the command.

## Consequences

- Good, because a consumer gets the whole distribution from one stable, versioned document, and agrees with lint on
  every number.
- Good, because the default lint path pays for no symbol under a threshold: the only shared cost is one `Option` test
  per node in the nesting walk.
- Bad, because the document cannot tell a method from a function, and lists `<anonymous>` functions only by position.
  A `method` kind or a path for nested names would be a new schema version.
- Bad, because measurements live in the lint cache namespace, so `poly cache stats` counts them with lint results; a
  namespace of their own would touch the cache layout and the stat index.
- Neutral, because it declines to honour `[lint.quality]` switches: a consumer that wants only what lint would report
  runs `poly lint`.
