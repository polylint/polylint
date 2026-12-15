# 0115 — rbcop as Its Own Ruby Lint Component

- Status: Accepted
- Date: 2026-12-15
- Related: ADR 0003, ADR 0039, ADR 0040, ADR 0070

## Context

Ruby files were formatted by `rubyfmt` in the `ruby` component and had no in-process linter; `rbcop`
was an opt-in catalog recipe that downloaded a binary and parsed RuboCop JSON. rbcop 0.4.0 is now a
crates.io library (`rbcop::{Config, lint, autocorrect}`), but it pins a vendored patched Prism 1.9
fork (`rbcop-ruby-prism` + `ruby-prism-sys 1.9.0`, `links = "prism"`). `rubyfmt` links upstream
`ruby-prism-sys 2.x` with the same `links = "prism"` key, so Cargo rejects a lockfile containing both
and one cdylib cannot load both Prism copies. `ruby-prism-sys` 1.9.0 also runs bindgen, requiring
libclang at build time.

## Decision

- **Separate component workspace.** `components-rbcop/` holds `poly-engines-rbcop` and its alef
  producer, with `rbcop = "=0.4.0"`. It is a registry dependency, but the Prism link conflict puts it
  in a workspace of its own like `r`, `secrets`, `pyrefly` and `tsrs`. The component is named `rbcop`,
  on by default, download-only, and serves `RbcopEngine` for Ruby (`name = "rbcop"`, lint-only).
- **Config and cache.** The engine reads the nearest `.rubocop.yml` with local `inherit_from`
  entries; a new `HostHook::RubocopConfig` salts the cache key with the config chain digest.
  `AllCops: Exclude` is honoured before linting. No options are read from `poly.toml`.
- **No catalog recipe.** The rbcop overlay entry is removed; `[tools.rbcop]` is no longer a recipe.
- **Upstream blockers tracked.** costajohnt/rbcop#857 asks for public per-offense edits and safe/unsafe
  applicability (autofix stays off until then); costajohnt/rbcop#858 asks for the Prism 2.x move that
  would drop libclang and allow merging into the `ruby` family. Tracking issues live in this repo.
- **Build requirement.** The component builder/CI/release targets need libclang for bindgen until
  #858 lands.

## Consequences

- Ruby linting needs no `rbcop` binary or Ruby runtime; `poly fmt` still uses rubyfmt in `ruby`.
- `rbcop` and `ruby` are both in the `ruby` preset and both default-on; a bundled binary links only
  `ruby` (rubyfmt) and embeds no component lock, so Ruby linting is unavailable in that build (missing
  `rbcop`) and needs a core build until #858 merges the component into `ruby`.
- `poly lint --fix` does not yet apply rbcop corrections (upstream API gap).
- The component is download-only and requires libclang at build/CI time until upstream Prism 2.x lands.
