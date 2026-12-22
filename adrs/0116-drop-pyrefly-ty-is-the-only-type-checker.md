# 0116 — Drop pyrefly: ty Is the Only Python Type Checker

- Status: Accepted
- Date: 2026-12-22
- Supersedes: ADR 0042
- Amends: ADR 0038
- Related: ADR 0039, ADR 0051

## Context

ADR 0038 made the Python type checker selectable (`[engines.python-types] backend = "ty"` or `"pyrefly"`), and
ADR 0042 put pyrefly in a cargo workspace of its own, `components-pyrefly/`, because it is a git dependency whose
library crate links `tikv-jemallocator 0.7` beside the `rumdl` pin of `components/`.

pyrefly is now stuck at 1.4.1. Upstream made `pyrefly::state` private (facebook/pyrefly 347), and the bridge
crate drives the checker through `State` and `Transaction`. Following upstream would mean rewriting the bridge
against an API pyrefly does not offer to embedders, while the third lockfile, the deny config, the release
matrix entry and the component archive keep costing maintenance. ty, by contrast, is consumed as published
`ty_*` crates inside the `python` component, is already the default backend, and needs no workspace of its own.

## Decision

ty is the only Python type checker, and the `pyrefly` component is removed.

- `components-pyrefly/` (its `Cargo.lock`, `deny.toml`, the `poly-engines-pyrefly` bridge and its generated
  `-component` crate) is deleted, with its `alef.toml` entry, its entry in the component index, its CI, audit,
  publish and mise jobs, its pre-commit hooks and the version-bump and license plumbing.

- `[engines.python-types] backend = "ty"` is unchanged. `backend = "pyrefly"` is a hard error, not a silent
  fallback to ty, and the run exits 2:

  > the pyrefly backend was removed in 0.39.0; ty is the only type checker, so remove `backend = "pyrefly"` from
  > `[python-types]` (or set `backend = "ty"`); rule codes differ, so re-map pyrefly codes in `per_file_ignores`
  > and `poly: allow[...]` directives to ty's

  The error comes from the default engine: no component declares `backend = "pyrefly"` any more, so the planner
  picks ty, which names the removed value.

- The shared-selection machinery (`Engine::selection`, `WireSelection`, `--only` / `--skip` by table name, the
  counted skip for an `--only` that selects nothing, the error for a backend whose component is unavailable) stays
  as a generic mechanism for engines that share a table. Its tests use a synthetic alternative backend instead of
  pyrefly. The component protocol is unchanged.

- The standalone `pyrefly` CLI remains in the tool catalog and can still run as a hook command.

## Consequences

- A breaking change before 1.0 (a minor release): a config with `backend = "pyrefly"` fails until it is edited.
  Findings change with the checker, so `per_file_ignores` entries and `poly: allow[...]` directives that name
  pyrefly rule codes (`bad-assignment`, `missing-import`, ...) must be re-mapped to ty's codes.
- One fewer lockfile, deny config, release-matrix entry and component archive; the git pin on pyrefly and its
  crates.io watch entries go away.
- ty's and pyrefly's checks were comparable in cost on a small project (ADR 0042 measurements), so no
  performance regression is expected.

## Alternatives considered

- **Port the bridge to pyrefly's public API.** Rejected: upstream offers no embedding API after making
  `pyrefly::state` private, and the bridge would track unstable internals.
- **Keep pyrefly pinned at 1.4.1.** Rejected: the component would freeze while ruff and ty move on, and it keeps a
  third lockfile alive for one frozen dependency.
- **Accept `backend = "pyrefly"` and run ty instead.** Rejected: the rule codes differ, so a silent switch would
  leave suppressions that no longer match and findings that reappear without explanation.
