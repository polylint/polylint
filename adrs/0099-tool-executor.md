# 0099 — A `ToolExecutor` Seam for the Tools a Run Starts

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0073, ADR 0083

## Context

Native formatters, catalog tools, recipe tools and the version and presence probes are started through one function,
`tool_run::run`, which runs the child in its own process group, enforces a deadline and an output cap, and registers
the group so it can be killed. The funnel was closed: a host could not run tools in a container or as an isolated
user, send them to a remote executor, record or replay invocations in tests, apply its own policy, or choose a
budget for one run. The deadline was selected by invocation kind and could be overridden only through the
process-wide `POLY_TOOL_TIMEOUT_SECS`.

## Decision

- **`poly_engine_api::tool_executor::ToolExecutor` is a synchronous trait** with one method,
  `run(&self, &ToolInvocation) -> anyhow::Result<ToolOutput>`. The call site blocks a rayon worker on a child, so the
  trait is synchronous; an adapter over an async service can block on it without changing the trait.
- **`ToolInvocation` describes the call** (program, arguments, working directory, environment, stdin, the tool's
  name, its `ToolKind` and its `ToolBudget`). It is `#[non_exhaustive]`, so fields can be added.
  `ToolOutput` is the existing output type promoted, with the child CPU time added.
- **`LocalProcess` is today's behaviour** and the executor of a run that sets none. It lives in `poly-core`, which
  owns the children registry; it is public so an executor can delegate the calls it lets through.
- **The seam is carried on the run's `RunContext` as a typed extension.** `poly-config` cannot depend on
  `poly-engine-api`, so `RunContextBuilder::extension_with::<T>` stores a value of any type and
  `RunContext::extension::<T>()` reads it. `RunContextToolsExt` adds `tool_executor` and `tool_budgets` on the
  builder; workers read the settings through `ToolRunConfig::current()`.
- **A run's budget replaces the whole `ToolBudget` of its kind** (deadline and stdout cap), ahead of
  `POLY_TOOL_TIMEOUT_SECS`, which remains the CLI default. The environment is not touched.
- **Probes go through the executor.** A run whose context sets tool settings uses its own probe memo, and a tool is
  present if its executor can start it: the host `PATH` is not consulted. A run without such settings uses the
  process-wide memos as before. The run's memo belongs to its context, so its answers, "not available" included, last
  as long as that context and are shared by every run reusing it.
- **Only per-file lint and format tools, recipe tools and the probes go through the executor.** Batch mirror files
  and `$OUTPUT` report files are written on the local filesystem, so a remote executor must share it.

## Out of scope

- `git` spawns (discovery's `ls-files`, the recipe layer's revision lookups) and the hook and whole-project
  supervisors keep their own paths.
- **No `RunControl` yet.** The trait takes no cancellation handle because that seam is a separate, unmerged change;
  `ToolInvocation` being `#[non_exhaustive]` lets it add one. Killing only one run's tool processes on stop is
  deferred to it.
- **The sandbox needs no change.** A guard would belong in the dispatcher before the executor is looked up.

## Consequences

- Good, because a host can isolate, route, record or limit tools per run, probes included, and overlapping runs with
  different executors do not share state.
- Good, because default behaviour, output and exit codes are unchanged.
- Bad, because a remote executor must share the filesystem for batch and report files.
