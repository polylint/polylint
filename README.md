<!-- markdownlint-disable MD033 MD041 -->
<div align="center">

<img src="docs/media/polylint-banner.svg" alt="polylint — one linter, every language" width="820">

# polylint

**One linter and formatter for every language in your repository.**

polylint is a small binary, `poly`, driven by one `poly.toml`. It fetches the engine each language in your
repository needs — ruff, oxc, biome, mago, sqruff and more, as signed, checksum-verified components — uses the
canonical tools you already have (`rustfmt`, `gofmt`, `shellcheck`), and runs ecosystem linters such as
golangci-lint, hadolint, actionlint and buf as built-in recipes. Everything reports through one format, one exit
code and one cache.

40+ languages and file formats with a dedicated tool · tree-sitter formatting for 300+ more · baseline files for
adopting an existing repo · per-symbol metrics · git hooks and commit linting · monorepo-aware config · MCP server,
embedding SDK and agent plugins

[![CI](https://img.shields.io/github/actions/workflow/status/polylint/polylint/ci.yaml?style=flat-square&cacheSeconds=300)](https://github.com/polylint/polylint/actions/workflows/ci.yaml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green?style=flat-square)](LICENSE)
[![Docs](https://img.shields.io/badge/docs-polylint.github.io%2Fpolylint-blue?style=flat-square)](https://polylint.github.io/polylint/)

[How it works](#how-it-works) · [Quick start](#quick-start) · [Adopting](#adopting-an-existing-repository) ·
[Languages](#languages) · [Why polylint](#why-polylint) · [Embedding](#embedding-observability-and-long-lived-hosts) ·
[Install](#installation) · [Docs](https://polylint.github.io/polylint/)

</div>

---

## How it works

```mermaid
flowchart LR
  R["your repository"] --> C["poly core<br/>discover · plan · cache · hooks"]
  C -->|"per language, on demand"| K["signed components<br/>ruff · oxc · biome · mago · sqruff · rubyfmt · shfmt …"]
  C -->|"if installed"| H["host tools<br/>rustfmt · gofmt · shellcheck · zig fmt …"]
  C -->|"opt-in"| P["recipes<br/>golangci-lint · hadolint · buf · checkstyle …"]
  C -->|"everything else"| T["tree-sitter tier<br/>300+ grammars"]
  K & H & P & T --> O["one report · one exit code<br/>pretty · JSON · TOON · MCP"]
```

- **Components** — the engines (Rust crates, plus a Go sidecar for shell and Go), signed and pinned to your poly version,
  downloaded once per language and cached. No Python, Node or Ruby runtime is needed for them. A needed component
  that cannot be installed is exit `2` (or a counted skip, if you ask for that), never a silent downgrade.
- **Host tools** — a language's canonical CLI when it is on `PATH`: `rustfmt`, `gofmt` and `shellcheck` on by
  default, `zig fmt`, `google-java-format`, `ktfmt`, `swift-format`, `dart format`, `gleam format` and `styler`
  opt-in. Absent, the language falls through to tree-sitter formatting with a notice.
- **Recipes** — ecosystem tools enabled with `[tools.<name>]`, run batched, with findings parsed per line. Most can
  download a checksummed release (`install = "auto"`); tools that need the JVM, Node or Python use the runtime
  already on your machine. polylint never bundles a runtime.
- **Tree-sitter tier** — best-effort formatting for languages with nothing better. Grammars are fetched on demand.
- **On every language** — a code-quality metrics engine and a 42-rule ast-grep pack, at warning severity.
- **Adopting an existing tree** — `poly baseline write` records today's findings in a committed JSON file, and
  `poly lint --baseline <file> --baseline-fail-on new` fails only on findings that appeared since.
  `--fail-on <severity>` and `--max-warnings <N>` widen the gate without rewriting rule severities.
- **Beyond the CLI** — `poly metrics` prints every function and type's measurements; an opt-in build exports
  OpenTelemetry; `polylint-sdk` embeds the pipeline in a Rust program, with an optional `polylint-service` tower
  adapter; and `[components] isolation = "process"` contains a component crash in a child process.
- **Never silent** — a file nothing could check is counted and named; `--deny-skips` makes that a CI failure.

Files are discovered once (respecting `.gitignore`) and processed in parallel. The result cache is keyed by file
bytes, engine, engine version and resolved config, so an upgrade or a config change invalidates exactly what it
affects. `--debug` prints per-file engine timing and cache hits, and `--timings` prints per-phase wall time and a
per-engine table. `-j N` sizes the worker pool, and `POLY_JOBS=N` caps it — and the sum of the pools a process
runs for overlapping rooted runs — without a config change.

---

## Quick start

```sh
curl -fsSL https://raw.githubusercontent.com/polylint/polylint/main/install.sh | sh
poly lint            # lint everything; the first run fetches the engines this repository needs
poly fmt --fix       # format everything
poly hooks install   # run both on every commit, without pre-commit or lefthook
```

The first `poly lint` downloads the components for the languages it finds (for a Python and TypeScript repository,
`python` and `web` among them), verifies each against the signed lock embedded in the binary, and caches it. Later
runs use the cache. The Linux musl build has every engine linked in and downloads nothing; see
[Installation](#installation).

```console
$ poly lint
./app.py
  warning  ruff  T201  5:5  `print` found
  warning  ruff  ANN201  4:5  Missing return type annotation for public function `main`
  error  ruff  F401  1:8  `os` imported but unused

3 issues found.
  2 files linted
  1 issue fixable with the `--fix` option
```

`poly fmt` without `--fix` is a dry run. Exit codes are a contract: `0` clean, `1` findings (or, for a `poly fmt`
dry run, files that would change), `2` the run verified less than it claims. `poly fmt --fix` exits `0` after
rewriting; add `--exit-nonzero-on-fix` for a CI step that must fail when the tree was not already formatted.

---

## Adopting an existing repository

A baseline records the per-file lint findings a tree already has, so a gate fails only on the ones that appear
since:

```sh
poly baseline write -o poly.baseline.json      # record today's per-file lint findings; commit the file
poly lint --baseline poly.baseline.json --baseline-fail-on new .
```

The baseline stores each finding's fingerprint, rule id, path, severity and title, plus the run's config
fingerprints and the paths it covered. `poly lint --baseline` classifies every finding `baseline: "new"` or
`"existing"`; the JSON `summary` gains `new`, `existing` and `fixed_since_baseline` counts, and findings the
baseline records but the run no longer finds are listed under `fixed_since_baseline`. Existing findings stay in
the report — the baseline changes the gate, not the output.

`--baseline` alone never changes the exit code. `--baseline-fail-on new` ignores existing findings when deciding
it, while `--fail-on` still decides which severities count; a run that did not verify (exit `2`) fails either way.
`write` refuses to replace an existing file without `--update`, which replaces it with the current run and reports
the entries it pruned. The default name `poly.baseline.json` is excluded from discovery, so `poly fmt` never
rewrites its layout. Print the schema with `poly config schema --kind baseline`.

See [Baselines](https://polylint.github.io/polylint/guides/baselines/).

---

## Languages

**How it runs**: `component <name>` is a signed download (linked in on the bundled build); `host` is a CLI used
when installed; `recipe` is an opt-in `[tools.<name>]` integration (↓ = polylint can download a pinned release on
macOS and Linux; RT = needs a host runtime); `ts` is the tree-sitter tier. **Q** = quality-tier lint, **AG** =
built-in ast-grep rules.

<!-- markdownlint-disable MD013 -->

| Language or files | Lint | Format | How it runs |
|---|---|---|---|
| Python | ruff; ty (opt-in type check) · Q · AG | ruff | component `python` |
| JavaScript, TypeScript, JSX, TSX | oxlint; skif (opt-in workspace check); tsrs (opt-in, experimental type check) · Q | oxc formatter | component `web` (`tsrs`) |
| JSON, JSONC | oxc parse errors | oxc formatter | component `web` |
| YAML | serde_yaml | oxc_formatter_yaml | component `web` |
| TOML | taplo | oxc_formatter_toml (taplo on request) | component `web` |
| Markdown, MDX | rumdl; adrlint (opt-in, ADRs) | oxc_formatter_markdown | component `web` |
| CSS, SCSS | biome | oxc_formatter_css (malva on request) | components `web`, `biome` |
| Less | — | oxc_formatter_css (malva on request) | component `web` |
| HTML, Vue, Svelte, Astro, Angular, XML, Jinja | — | markup_fmt | component `web` |
| GraphQL | graphql parse errors, biome | pretty_graphql | components `misc`, `biome` |
| SQL | sqruff | sqruff | component `sql` |
| PHP | mago | mago | component `php` |
| Ruby | Q · AG | rubyfmt | component `ruby` |
| Typst | — | typstyle | component `misc` |
| LaTeX | — | tex-fmt | component `misc` |
| Lua | selene | StyLua | component `lua` |
| Nix | — | alejandra | component `nix` |
| HCL, Terraform | hcl-edit; tflint (recipe ↓) | hclwrite port; tofu (recipe ↓), terraform (recipe) | component `misc` |
| Dockerfile | built-in rules; hadolint (recipe ↓) | — | component `misc` |
| `.env`, INI | dotenv, ini | — | component `misc` |
| Shell | shellcheck (host, default-on) | shfmt | component `sh` (Go sidecar) |
| Go | golangci-lint (recipe ↓) · Q · AG | gofumpt and goimports grouping (component `go`, Go sidecar; host `gofmt` in a bundled build); golangci-lint (recipe ↓) | component `go`, recipe |
| Rust | cargo clippy, sort, machete, deny (whole-project phase) · Q · AG | rustfmt (host, default-on) | host |
| Java | checkstyle (recipe ↓, RT: JRE) · Q · AG | google-java-format (host, opt-in); palantir-java-format (recipe ↓, native) | host, recipe |
| Kotlin | Q · AG | ktfmt (host, opt-in) | host |
| Swift | AG | swift-format (host, opt-in) | host |
| Zig, Dart, Gleam | — | zig fmt, dart format, gleam format (host, opt-in) | host |
| R | jarl · Q | air (no R install); styler (host, opt-in) | component `r` |
| Groovy | npm-groovy-lint (recipe, RT: Node) | npm-groovy-lint | recipe |
| Protobuf | buf (recipe ↓) | buf | recipe |
| Starlark, Bazel | buildifier (recipe ↓) | buildifier | recipe |
| GitHub Actions workflows | actionlint (recipe ↓); gau (recipe) | — | recipe |
| Helm charts | helm, helm-template (recipe ↓) | — | recipe |
| `pyproject.toml` | — | pyproject-fmt (recipe, RT: Python) | recipe |
| C, C++, C# | Q (C# also AG) | tree-sitter | ts |
| Elixir | AG | tree-sitter | ts |
| 300+ other grammars | — | tree-sitter, best effort | ts |
| Any text | typos (opt-in) | — | component `typos` |
| Markdown prose, code comments | harper (opt-in, grammar and style) | — | component `prose` |
| Any language | uncomment (opt-in) | — | component `uncomment` |

<!-- markdownlint-enable MD013 -->

348 more tools from the embedded [mdsf](https://github.com/hougesen/mdsf) catalog can be enabled per tool, with
file-level verdicts. Recipe downloads are not available on Windows; install the tool yourself there. Full reference:
[Languages and engines](https://polylint.github.io/polylint/reference/backends/) and
[Toolchains, runtimes and recipes](https://polylint.github.io/polylint/guides/toolchains/).

---

## Why polylint

| If you use… | What changes |
|---|---|
| ruff, oxlint, biome, … individually | The same engines (ruff, oxc, biome and mago are linked as libraries), one config, one report format, one cache and one exit-code contract. No per-ecosystem toolchain for the built-in engines. |
| pre-commit or lefthook | `poly hooks` runs from `poly.toml`, checks a snapshot of the staged index rather than your worktree, and needs no Python environment. `poly migrate` converts `.pre-commit-config.yaml` and `lefthook.yml`. |
| MegaLinter or Super-Linter | No Docker image: a native binary fast enough for local runs and git hooks as well as CI, with a content-hash cache and per-line findings from parsed reports. Trade-off: they wrap more linters. |
| dprint | polylint lints as well as formats. |

---

## Demos

Real recordings — `vhs` runs each command live. Tapes are in [`docs/media/tapes/`](docs/media/tapes/).

**Kubernetes: 31,303 files in one run.**

![poly linting the Kubernetes repository](docs/media/scale.gif)

**Django is not a Python repo** — it is Python, JavaScript, CSS, HTML, TOML, YAML and Markdown. One tool, one
config, one pass.

![poly formatting and linting Django](docs/media/polyglot.gif)

**Every report has a machine-readable form.** `--format toon` is compact enough to hand to an agent; `--format json`
is there when you want a document to parse.

![poly emitting TOON output](docs/media/toon.gif)

**An agent can skip the terminal entirely.** `poly mcp` speaks MCP over stdio and advertises four tools
(`check`, `fix`, `info`, `manage`) that mirror the CLI.

![the poly MCP server listing its tools](docs/media/agent.gif)

---

## Installation

```sh
curl -fsSL https://raw.githubusercontent.com/polylint/polylint/main/install.sh | sh   # macOS, Linux
brew install polylint/tap/polylint
pnpm add --global @polylint/polylint
pip install polylint
cargo binstall polylint
```

```powershell
irm https://raw.githubusercontent.com/polylint/polylint/main/install.ps1 | iex
scoop bucket add polylint https://github.com/polylint/scoop-bucket
scoop install poly
```

The installers verify the archive against `sha256sums.txt`; set `POLY_VERSION=0.40.1` to pin a release. Homebrew is
a rolling get-latest formula. The tap is `polylint/tap`: the formula in the old personal tap
(`goldziher/tap`) stopped at 0.35.0 when releases moved to the organization, so run
`brew uninstall goldziher/tap/polylint && brew install polylint/tap/polylint` to get current releases (that tap
holds other tools, so leave it in place). The npm and PyPI packages are named `polylint` because `poly` is taken on both
registries; **the command is `poly` on every channel**, with `polylint` as an alias. Details:
[docs/INSTALL-PACKAGES.md](docs/INSTALL-PACKAGES.md).

### Platforms and builds

| Target | Build |
|---|---|
| Linux x86_64 (glibc), Linux aarch64 (glibc) | core |
| Linux x86_64 (musl) | **bundled** |
| macOS aarch64 (Apple silicon) | core |
| Windows x86_64 | core |

Intel macOS is not supported from the release after 0.34.0 (build from source); Windows arm64 and Linux musl
aarch64 have no release binary.

A **core** build is under 25 MiB and downloads engine components on first use. The **bundled** build links every
engine and the MCP server in and downloads nothing. For controlled networks:

```sh
poly components sync .             # install what this directory needs, ahead of time
poly fetch --plan --format json .  # list every component and locked tool a run needs, with digests
poly fetch .                       # download and verify them (components and locked tools)
poly components import <archive>   # seed an air-gapped host
poly --offline lint .              # forbid every download (also POLY_OFFLINE=1)
```

`POLY_COMPONENT_MIRROR` points downloads at an internal mirror. See
[Components and offline use](https://polylint.github.io/polylint/guides/components/).

### GitHub Actions

```yaml
- uses: actions/checkout@v4
- uses: polylint/polylint@v0
  with:
    version: from-config # the release that `required_version` in poly.toml allows
    components: auto     # pre-install and cache the components this repository needs
- run: poly fmt .
- run: poly lint --deny-skips .
```

A fresh CI checkout is untrusted: add `env: POLY_TRUST: "1"` to the job when `poly.toml` sets
[gated keys](https://polylint.github.io/polylint/guides/trust/) such as `[hooks]` jobs or `[tools.<name>]`
arguments. See [`ACTION_USAGE.md`](ACTION_USAGE.md) for every input.

---

## Configure

polylint works with no config. When you want one:

```toml
# poly.toml
[discovery]
exclude = ["vendor/**"]

[engines.ruff]
extend_select = ["D"]

[tools.golangci-lint]
enabled = true

[hooks]
stages = ["pre-commit", "commit-msg"]

[hooks.builtin]
lint = true
fmt = true
commit = { stages = ["commit-msg"] }
```

- `poly migrate` reads existing ruff, taplo, markdownlint and typos configs, `.pre-commit-config.yaml` and
  `lefthook.yml`, and folds what it can honor into `poly.toml` (dry run by default; `--write` applies).
- Nested `poly.toml` files cascade in a monorepo; `poly.local.toml` layers local overrides; `extends` shares a
  baseline across repositories; `poly config show` prints the effective result.
- Unknown keys, sections and wrongly typed values are reported as warnings, never silently ignored.
- Keys that make poly run a program — `[tools.<name>]` `bin` paths, `env`, extra arguments and download URLs,
  whole-project `[hooks]` jobs, `[cache] dir` — are ignored in a repository you have not trusted, with one note
  naming them. Run `poly trust` once per clone (`poly trust --show` lists what it would allow), or set
  `POLY_TRUST=1` in CI. See [Repository trust](https://polylint.github.io/polylint/guides/trust/).

---

## Git hooks and commit linting

`poly hooks install` wires lint, format, file-safety and Conventional Commits checks into git from `[hooks]` in
`poly.toml`. Hooks run against a snapshot of the staged index, so unstaged edits neither hide nor cause failures.
`poly commit` lints and cleans commit messages. `poly hooks install` also records the repository as
[trusted](https://polylint.github.io/polylint/guides/trust/); `poly hooks run` and the git hooks refuse to run in
an untrusted repository, and after a pull that changes a gated key the next commit stops until you run `poly trust`
again. See [Git hooks](https://polylint.github.io/polylint/guides/hooks/).

---

## Agents and MCP

`poly mcp` is a stdio MCP server with four tools that mirror the CLI: `check` (lint or format
check, writes nothing), `fix`, `info` (version, config, validate, rules, components, cache; read-only) and `manage` (cache and
component maintenance). Every result identifies the binary that answered and separates
checked, skipped and errored files, so an agent can gate on what was actually verified.

```text
/plugin marketplace add polylint/polylint
/plugin install poly@poly
```

Any other MCP client runs it as `{ "command": "poly", "args": ["mcp"] }`. Plugins ship for Claude, Codex, Cursor,
Gemini, Kimi, OpenCode, Factory, Hermes, Pi, Agent Plugins and Copilot, and assume `poly` is already on `PATH`;
see [plugin/README.md](plugin/README.md) and
[Agents and MCP](https://polylint.github.io/polylint/guides/agents-and-mcp/).

---

## Embedding, observability and long-lived hosts

- **`poly metrics`** prints the per-symbol measurements of every file — lines, parameters, cyclomatic complexity
  and maximum nesting for each function and type, whatever the quality thresholds are — as one versioned JSON
  document (or TOON). It is the whole distribution behind the quality findings, not just the values over a
  threshold. See the [CLI reference](https://polylint.github.io/polylint/reference/cli/#poly-metrics--per-symbol-metrics).
- **OpenTelemetry is opt-in at build time.** A binary built with `--features otel` stays silent until
  `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set, then exports one root span per
  run, a child span per engine call and per subprocess tool, and run, engine, finding, cache and tool metrics
  over OTLP (gRPC or HTTP/protobuf). Attributes are allow-listed, so no span or metric carries a file path, a
  diagnostic message or source text; an unreachable collector logs one warning and never changes the result. See
  [Observability](https://polylint.github.io/polylint/guides/observability/).
- **`polylint-sdk`** drives the same lint and format pipeline from Rust: one long-lived, cloneable `Linter` over
  the cache, component host and worker budget; owned request types; and a closed error enum. **`polylint-service`**
  wraps it in a `tower::Service` for a Tokio host that wants its own timeout, concurrency limit and cancellation.
  Neither crate is published to crates.io yet (`publish = false`), so embed them from a path or git dependency.
  See [Embedding polylint](https://polylint.github.io/polylint/guides/embedding/) and
  [the tower adapter](https://polylint.github.io/polylint/guides/tower-service/); the decisions are ADR 0110 and
  ADR 0112.
- **Component process isolation** lets a long-lived host (`poly mcp`, an editor integration, an embedding program)
  set `[components] isolation = "process"` and run a component's executable in a child instead of loading its
  library into the host. A crash or stack overflow then fails only the files in flight; a bounded respawn
  (`sidecar_restarts`, default `0`) serves later files, and other components and concurrent runs keep going. It
  contains a crash; it is **not** a sandbox. No in-tree Rust engine has an executable form yet, so `process`
  reports one through `on_missing` as `no_executable_form` rather than silently loading it in-process. See
  [Process isolation](https://polylint.github.io/polylint/guides/components/#process-isolation).

---

<details>
<summary><strong>What runs out of the box</strong></summary>

<!-- markdownlint-disable MD013 -->

| Engine | What it enables by default |
|---|---|
| **ruff** (Python) | 22 selector groups: ruff's own `F`, `E4`, `E7`, `E9`, plus `W6`, `I`, `UP`, `B`, `ANN`, `SIM`, `C4`, `RET`, `FURB`, `PERF`, `TRY`, `BLE`, `S110`, `C90`, `PLR`, `T20`, `TC`, `PTH`, `RUF`, `ARG`. `E1`/`E2`/`E3`/`W1`/`W2`/`W3` stay off because the formatter owns them, and seven noisy members are turned back off: `B008`, `RUF100`, `ANN002`, `ANN003`, `ARG002`, `PLR2004`, `TRY003`. Line length 120, docstring code formatted at width 120. |
| **oxlint** (JS/TS) | oxlint's own default is `correctness` only. poly adds `suspicious`, `pedantic`, `complexity`, `typescript/no-explicit-any`, `typescript/no-non-null-assertion` and `no-console`, all at warning. `restriction`, `style` and `nursery` stay off; `no-underscore-dangle`, `max-lines-per-function`, `max-lines` and `max-classes-per-file` are turned back off. |
| **mago** (PHP) | PHP 8.4, with six maintainability metrics downgraded from error to warning: `cyclomatic-complexity` (15), `excessive-parameter-list` (5), `too-many-methods` (10), `too-many-properties` (10), `too-many-enum-cases` (20), `kan-defect` (1). |
| **rumdl** (Markdown) | Five rumdl-proprietary stylistic rules disabled, plus four more for MDX. Line length 120. |
| **biome** (CSS/SCSS, GraphQL) | The `correctness` and `suspicious` rule groups. Accessibility, style, complexity, performance and security are opt-in. |

<!-- markdownlint-enable MD013 -->

Two cross-cutting lint tiers are on by default for every language, and three more are opt-in:

- **The code-quality engine** (on) — tree-sitter metric rules, listed below.
- **The built-in ast-grep pack** (on) — 42 rules across C#, Elixir, Go, Java, Kotlin, Python, Ruby, Rust and Swift.
  16 are on by default; the other 26 ship `severity: off` and are one config line away. Your own rules under
  `[engines.astgrep] rule_dirs` sit above the pack — a rule with the same `id` replaces the built-in one.
- **`typos`** (opt-in) — spell-checks identifiers, comments and strings: `[engines.typos] enabled = true`.
- **`uncomment`** (opt-in) — comment removal, built on [uncomment](https://github.com/polylint/uncomment).
- **`harper`** (opt-in) — grammar and style checks on Markdown and on the comments of every language with a
  loaded grammar: `[engines.harper] enabled = true`. Spell-checking stays off unless selected.

| Quality rule | Default |
|---|---|
| `file-too-long` | 1000 lines |
| `function-too-long` | 80 lines |
| `type-too-long` | 300 lines |
| `too-many-parameters` | 6 |
| `nesting-too-deep` | 4 |
| `cyclomatic-complexity` | 20 |
| `lazy-ignore` | on |
| `magic-number` | opt-in — allows −1, 0, 1, 2, 10, 100 |
| `law-of-demeter` | opt-in — chain depth 3 |
| `uncollected-test-file` | on for Python, Go, Ruby — a test name the runner will not collect |

The quality engine never duplicates an engine rule: where ruff or oxlint already covers a metric, it defers. It
counts as lint coverage only for languages whose control flow it can model — Python, Rust, Go, JavaScript, JSX,
TypeScript, TSX, Java, Kotlin, C, C++, C# and Ruby. Everything these tiers report is **warning** severity, and
warnings alone do not fail a run, so turning polylint on does not redden an unconfigured CI.

The six metric rules (`file-too-long`, `function-too-long`, `type-too-long`, `too-many-parameters`,
`nesting-too-deep`, `cyclomatic-complexity`) also put the measurement in each finding's `metadata`: `value`,
`threshold`, `unit` (`lines`, `params`, `depth` or `complexity`) and `symbol`, the enclosing function, method or type
name (absent for `file-too-long` and for an anonymous function). JSON output carries it, and `--verbose` pretty output
prints it; the default pretty output is unchanged.

`poly metrics` prints the measurements of every function and type, whatever the thresholds are, as one versioned JSON
document (`--format json`, the default, or `toon`); see the [CLI reference](https://polylint.github.io/polylint/reference/cli/) and
[ADR 0093](adrs/0093-poly-metrics-per-symbol-document.md).

[adrlint](https://github.com/polylint/adrlint) is an opt-in MADR engine for numbered ADR files (`NNNN-*.md`),
enabled with `[engines.adrlint] enabled = true`; see
[ADR 0037](adrs/0037-adrlint-madr-linting.md) and [ADR 0041](adrs/0041-adrlint-tree-wide-rules-as-project-check.md).
`poly adr new <title>` creates the next numbered record, and `poly adr lock` and
`poly adr unlock <file> --reason <text>` maintain `adrlint.lock`, with no standalone adrlint install.

</details>

---

## Performance

Release build, Apple Silicon, cold cache (`--no-cache`), best of three runs on an idle machine.
`poly lint --workspace never` and `poly fmt` over the whole repository, counting the files
poly actually inspected. These are poly's own numbers — **not** a comparison against ruff,
oxlint, biome or anything else; no such benchmark was run.

<!-- markdownlint-disable MD013 -->

| Project | `poly lint` | Findings | Peak RSS | `poly fmt` |
|---|---|---|---|---|
| Django | 3,113 files in **0.82s** | 66,839 | 0.21 GB | 5,539 files in 0.30s |
| home-assistant | 25,443 files in **3.5s** | 376,829 | 0.48 GB | 25,559 files in 1.2s |
| Kubernetes | 21,657 files in **6.8s** | 41,576 | 0.40 GB | 21,824 files in 12.9s |
| prettier | 7,057 files in **1.9s** | 19,373 | 0.40 GB | 7,450 files in 0.44s |
| TypeScript | 32,606 files in **13.3s** | 179,586 | 0.52 GB | 40,012 files in 4.0s |

<!-- markdownlint-enable MD013 -->

Kubernetes is the one repository where formatting costs more than linting: its Go files go
through the host `gofmt`, one subprocess per file, and ~20,000 process spawns dominate the run.

Repeat runs are faster — Django re-lints in 0.71s warm against 0.82s cold: a cache hit skips the
engine entirely, and everything else is split across cores.

---

## Documentation

- [Quickstart](https://polylint.github.io/polylint/start/quickstart/) — install, first run, first config.
- [Adopting polylint in a polyglot repo](https://polylint.github.io/polylint/guides/adopting/) — migration,
  rollout, CI.
- [Baselines](https://polylint.github.io/polylint/guides/baselines/) — record existing findings, gate on new
  ones, refresh the file.
- [Configuration](https://polylint.github.io/polylint/guides/configuration/) — every key, rule selection, inline
  suppression, monorepo cascading, shared and remote config.
- [Toolchains, runtimes and recipes](https://polylint.github.io/polylint/guides/toolchains/) — host tools, recipe
  downloads, host runtimes, reproducibility.
- [Components and offline use](https://polylint.github.io/polylint/guides/components/) — bundled and core builds,
  `[components]`, mirrors, air-gapped hosts.
- [Git hooks](https://polylint.github.io/polylint/guides/hooks/) — `poly hooks install`, builtin hooks, staged
  isolation, timeouts, concurrency, caching.
- [Repository trust](https://polylint.github.io/polylint/guides/trust/) — which config keys run programs, what
  `poly trust` records, CI and MCP.
- [Migrating to the v2 config schema](https://polylint.github.io/polylint/guides/migrating-to-v2/) — the
  `poly.toml` v2 schema and the removed CLI flags.
- [CLI reference](https://polylint.github.io/polylint/reference/cli/) — every subcommand and flag, and the
  exit-code contract.

---

## Contributing

Keep changes small and test-backed. A new or changed engine needs known-bad and known-unformatted fixtures under
`crates/poly-core/tests/`, and must preserve the uniform `Engine` boundary. Before committing:

```sh
poly hooks install   # wires lint/format/cargo checks into git; they run on every commit
cargo test --workspace --no-fail-fast
```

For an offline source build, prewarm Cargo's cache and stage the `parser-sources-<version>.tar.zst`
archive and its `.sha256` sidecar from the [language-pack release](https://github.com/xberg-io/tree-sitter-language-pack/releases)
matching `Cargo.lock`. Keep both files together and point `TSLP_SOURCE_BUNDLE_URL` at the archive's
absolute `file://` URL. The build verifies the checksum and embeds the structural queries from the
archive. Use this environment override only when the build resolves a single language-pack version.
Leave `TSLP_OFFLINE` unset so the build reads the staged bundle, then build with the locked dependencies.

```sh
CARGO_NET_OFFLINE=true cargo build --locked -p poly-cli
```

To disable downloads when running the resulting binary, use `POLY_OFFLINE=1` or `--offline`.

For anything touching the runner, an engine, or the rule pack, also run the hardening harness. poly's
own fixtures are small and chosen to exercise a known path; the harness runs poly over real
third-party trees and checks the things fixtures cannot — that no file errored, that formatting
converges in two passes, that the cache never serves a different answer than a cold run, and that no
language poly claims to lint reports `no lint rules for` it:

```sh
mise run harden           # pinned third-party repositories
mise run harden:local     # the sibling working trees next door, read-only
mise run harden:generated # machine-generated code (corpus C)
```

It also reports per-rule finding counts per repository, which is how a pack rule earns a default
severity. See [`docs/harden-corpus.md`](docs/harden-corpus.md) for what each corpus is allowed to
assert, and why a count needs a pinned input while an invariant does not.

For anything touching an engine component, run the component dev loop. `components:dev` builds the
named components (`sql` when none is named) in debug, packages them unsigned and writes a `file://`
lock under `target/components/`. `components:parity` then tests `poly-core` with `engine-sql` off and
the `dev-lock` feature on, so sql can only come from the component: the lint and format output must
match the in-process snapshots byte for byte, and a component whose hash differs from its lock must
fail the run:

```sh
mise run components:dev      # build sql (or: mise run components:dev web ruby) and write the dev lock
mise run components:parity   # components-mode tests; fails, never skips, if the lock is missing
```

`dev-lock` makes poly read the lock named by `POLY_COMPONENT_DEV_LOCK`. It is for development only,
and the release workflow fails a binary that was built with it.

---

## polylint organization

polylint is part of [polylint](https://github.com/polylint), high-performance Rust linters and formatters built for
agentic workflows. Sibling tools:

| Tool | What it does |
|---|---|
| [skif](https://github.com/polylint/skif) | JS/TS dependency, manifest and dead-code linter for npm, pnpm, yarn and bun workspaces |
| [adrlint](https://github.com/polylint/adrlint) | Linter for MADR architecture decision records |
| [uncomment](https://github.com/polylint/uncomment) | Tree-sitter comment removal and linting |

poly embeds all three as opt-in engines. Install any of them from the Homebrew tap (`brew tap polylint/tap`) or
the Scoop bucket (`scoop bucket add polylint https://github.com/polylint/scoop-bucket`).

---

## License

MIT - see [LICENSE](LICENSE).
