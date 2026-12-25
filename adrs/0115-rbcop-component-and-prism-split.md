# 0115 — rbcop as Its Own Ruby Lint Component

- Status: Accepted
- Date: 2026-12-15
- Related: ADR 0003, ADR 0039, ADR 0040, ADR 0070

## Context

Ruby files were formatted by `rubyfmt` in the `ruby` component and had no in-process linter; `rbcop`
was an opt-in catalog recipe that downloaded a binary and parsed RuboCop JSON. rbcop is a crates.io
library (`rbcop::{Config, lint, autocorrect}`). Its 0.4.0 release pins a vendored patched Prism 1.9
fork (`ruby-prism-sys 1.9.0`, `links = "prism"`), while `rubyfmt` links upstream `ruby-prism-sys 2.x`
with the same `links = "prism"` key, so Cargo rejects a lockfile containing both and one cdylib
cannot load both Prism copies; 1.9.0 also runs bindgen, requiring libclang at build time. 0.4.0's
library API exposes neither per-offense edits with safe/unsafe applicability, nor a cop listing, nor
per-file warnings.

## Decision

- **Separate component workspace.** `components-rbcop/` holds `poly-engines-rbcop` and its alef
  producer. It depends on `polylint-rbcop` (package name; the library is still `rbcop`), Polylint's
  published fork of rbcop that carries the library API and Prism 2.x until upstream releases them.
  The component is named `rbcop`, on by default, download-only, and serves `RbcopEngine` for Ruby.
  The workspace stays separate from `components/` until the lockfile merge is done and verified.
- **Config and cache.** The engine reads the nearest `.rubocop.yml` with local `inherit_from`
  entries; a new `HostHook::RubocopConfig` salts the cache key with the config chain digest.
  `AllCops: Exclude` is honoured before linting. The `poly.toml` options are `fail_level` (in `[lint.ruby.rbcop]`) and `formatter` (in `[engines.rbcop]`, so lint and fmt agree). With `fail_level`, an offense at or above it is an error, a lower one a warning, except `info`, which stays info (default `refactor`, RuboCop's `--fail-level`, so `poly lint --fail-on error` exits as RuboCop does). `formatter` (`auto`, `rubyfmt`, `rbcop`) picks who `poly fmt` runs for a Ruby file: `auto` is rbcop where a `.rubocop.yml` governs the file and rubyfmt elsewhere. Where rubyfmt formats, rbcop turns off the cops rubyfmt decides (string quotes and a measured set of `Layout` cops) unless the project's `.rubocop.yml` names them; where rbcop formats, it turns off none.
- **No catalog recipe.** The rbcop overlay entry is removed; `[tools.rbcop]` is no longer a recipe.
- **Fixes and warnings.** Linting records each offense's correction (`Config::record_edits`) and the
  engine reports it as a fix: safe when `-a` applies it, unsafe when only `-A` does. A file whose
  bytes differ from the text rbcop inspected (CRLF, invalid UTF-8) is reported without fixes. Config
  warnings (`config-warning`) and per-file warnings (`file-warning`) are warning diagnostics. The
  engine lists its cops as a `RuleCatalog`; that facet is not carried over the component wire.
- **Prism 2.x.** `ruby-prism-sys` 2.x needs no libclang at build time; `ruby-rbs-sys` (through `polylint-rbcop-rubydex`) still runs bindgen, so rbcop's builds still need libclang.

## Consequences

- Ruby linting needs no `rbcop` binary or Ruby runtime; `poly fmt` uses rubyfmt in `ruby` unless `formatter` selects rbcop's safe autocorrections (`rbcop::autocorrect` in safe mode). The host plans one formatter per file: the planner makes rubyfmt decline the files rbcop takes, and rbcop's `format` declines the rest, both through `Formatter::rbcop_formats`.
- `rbcop` and `ruby` are both in the `ruby` preset and both default-on; a bundled binary links only
  `ruby` (rubyfmt) and embeds no component lock, so Ruby linting is unavailable in that build (missing
  `rbcop`) until the component is merged into `ruby`.
- `poly lint --fix` applies rbcop's safe corrections, and its unsafe ones with unsafe fixes enabled.
- `polylint-rbcop` is a fork: once upstream releases the same API the dependency returns to `rbcop`.
