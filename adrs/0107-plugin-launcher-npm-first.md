# 0107 — The Agent Plugin Resolves poly Through npm Before Any Download

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0022, ADR 0010

## Context

Every generated plugin bundle starts `poly mcp` through `plugin/scripts/mcp-launch.sh`. The launcher
pins the release it ships with (`PINNED_VERSION`) and refuses a cached or `PATH` binary older than
that pin, so a plugin update cannot keep running a stale poly.

Its original tiers were: a cached or `PATH` binary, then `brew install polylint/tap/polylint`, then a
GitHub release archive. Two of those fail where agents actually run. A sandboxed agent host usually
has no Homebrew and no writable package manager, and outbound `curl` to `github.com` is commonly
blocked while a package registry mirror is reachable. The `brew` tier also mutates the host, which a
plugin should not do implicitly. The launcher had no npm tier even though `@polylint/polylint` already
ships the same prebuilt binaries through per-platform optional dependencies (ADR 0010), and its
repository constant still named the pre-move `Goldziher/poly`.

Separately, the MCP Registry (`registry.modelcontextprotocol.io`) is where MCP clients discover
servers. It verifies the npm package itself: the package must exist at the entry's version and carry
an `mcpName` equal to the entry name.

## Decision

- **Tier order is cached/`PATH` binary → exact npm package → explicit `brew` → download.** The cached
  binary or the one on `PATH` wins whenever it reports at least `PINNED_VERSION`; otherwise the
  launcher runs `npx --yes @polylint/polylint@<exact pin>`, which resolves the per-platform optional
  dependency. `npx` needs `node` and `npx` on `PATH`; when either is missing the tier is skipped. The
  package is resolved through a `--version` probe before `npx` replaces the launcher process, so an
  unreachable registry falls through to the archive tier instead of ending startup. npm's update
  notifier, fund and audit notices are disabled so only the server protocol reaches stdout.
- **`brew` runs only when explicitly requested.** `POLY_LAUNCHER=auto|npx|brew|download` selects the
  tier; `auto` never installs through Homebrew, because that mutates the host package manager. The
  GitHub archive download stays the last resort, and every failure path names the npm command first.
- **The npm package carries the registry identity.** `npm-package/package.json` sets
  `mcpName = "io.github.polylint/polylint"`, and a root `server.json` describes the same entry with
  one npm package and the `mcp` positional argument.
- **The registry publication is additive and best-effort.** `publish.yaml` publishes `server.json`
  after `publish_npm` with `github-oidc`, pins and checksums the `mcp-publisher` binary, skips when the
  registry already holds the version (registry versions are immutable), and is deliberately outside
  every `finalize_release` dependency chain so a registry outage cannot re-draft a release.
- **The pin moves with the release.** `mise run plugin:sync-version` rewrites `server.json`, the
  launcher pin and the plugin version together, and `publish.yaml` refuses a release whose
  `server.json` or `mcpName` disagrees with the tag.

## Consequences

- Positive: the plugin starts in sandboxed and network-restricted hosts where Homebrew and GitHub are
  unavailable, without mutating the host, and MCP clients can discover the server through the registry.
- Positive: the launcher and the registry describe exactly one package, so the binary a client runs is
  the binary the registry verified.
- Negative: the npm tier requires `node` and `npx`; a host with neither falls through to the explicit
  download. `npx` reads the package from the registry at run time, so the launcher relies on npm's
  integrity metadata rather than a checksum embedded in the plugin. A cold `npx` cache downloads the
  package once per version.
- Negative: a registry publication can lag or fail without failing the release; the failure is visible
  in the workflow run and is retried by re-running the job, not by re-tagging.

## Alternatives considered

- **Bundle the binary in every plugin bundle.** Rejected: multiplies the release size by the platform
  count for every runtime profile, and a plugin update would carry a binary nobody installed.
- **Download from GitHub first.** Rejected: the sandbox case this change exists for.
- **`brew` first, as before.** Rejected: it mutates the host and fails in sandboxes.
- **A registry entry without the npm package (`mcpName`).** The registry verifies the package, so an
  entry it cannot verify is rejected at publish time.
