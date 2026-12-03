# 0101 — A Run Reports Its Own Timings and Streams Its Progress

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0043, ADR 0083

## Context

A run is a black box until it returns: `lint_run` hands back one `LintRun`, and `RunOptions` has no callback, so a host
can neither show progress nor stream findings as they arrive. Observability has the same shape: timings are a
process-global collector (`timings::enable` / `timings::take`) that every run in the process writes into, so two
concurrent runs report each other's engine calls, and the report never reaches a machine consumer — not
`--format json`, not an MCP result. The only `tracing` span in `poly-core` is the phase guard.

ADR 0083 gave a run a container of its own (`RunContext`) and named cancellation, a tool executor, a cache store and an
event sink as the seams that would live beside it. The process-global timings collector is the same defect as the
process-wide statics it replaced.

## Decision

- **`RunOptions::timings` collects per run.** A run with it creates a `RunTimings`, records its phases and engine calls
  into it, and returns the drained `TimingsReport` on `LintRun::timings` / `FormatRun::timings`. No process collector is
  touched. `timings::enable` / `take` stay for the CLI's own phases outside a run, unchanged.
- **The report is a document field, opt-in.** `LintDocument::timings` / `FormatDocument::timings` carry it only when the
  run collected it (`skip_serializing_if = "Option::is_none"`), so a document from a run without `--timings` is
  byte-identical to before the key existed. Phases serialize as `{ phase, wall }` rather than a name/duration tuple.
- **`RunOptions::events` carries a `RunEvents` sink.** One start/finish pair per `Phase` (`Planning`, `Linting` or
  `Formatting`, `Reporting` — the finish reported even when a `?` ends the phase early, through a drop guard), exactly
  one `file_done` per discovered file (`Checked`, `Cached`, `Skipped(reason)`, `Errored`), the findings a file kept
  **after** suppression and before sorting, and each `DegradedTool`.
- **The sink observes and never participates.** Every method has an empty default, a run with `None` costs one `Option`
  test per event, and no outcome depends on what a sink does. Implementations run on the run's worker threads and must
  be `Send + Sync`.
- **Each per-file engine call is its own `tracing` span** named `engine`, with `engine`, `path` and `language` fields,
  inside the existing phase span. Disabled-level cost when no subscriber is installed.
- **`--log-format json`** renders stderr log lines as one JSON object each (timestamp, level, fields, target, spans).
  It changes only the subscriber: stdout, the document and the exit code are untouched, and a non-log stderr note (the
  untrusted-repository notice, a `--timings` block) still prints as text.

## Consequences

- Good, because a host — `poly mcp`, an editor, a build tool — can show progress and stream findings while the run is
  going, and can receive the timings structurally instead of scraping stderr.
- Good, because two concurrent runs report only their own timings; the collector is no longer a process-wide sink.
- Good, because diagnostics are streamed from the assembled results, so what a sink hears is what the report says: after
  every suppression mechanism and after the project phase merged its findings.
- Neutral, because `RunOptions` gains two fields. It is not `#[non_exhaustive]`, so exhaustive struct literals break —
  the same accepted cost as `context` in ADR 0083.
- Bad, because a sink runs on worker threads and can stall the file it reports. That is documented on the trait; a sink
  that must block is expected to hand the event to a queue of its own.

## Alternatives considered

- **Emit diagnostics from inside the per-engine loop.** Rejected: findings there are pre-suppression (per-file ignores
  and in-source directives run afterwards), so a sink would hear findings the run then drops.
- **A channel instead of a trait object.** Rejected: a trait lets a host fan one run into several sinks and needs no
  bounded-buffer policy poly cannot know; a channel adapter is a few lines over the trait.
- **Keep one global collector and tag each record with a run id.** Rejected: the collector is drained by whichever run
  finishes first, which is the leak this removes.
- **Make `--log-format json` the only subscriber.** Rejected: the text line is the CLI's human surface, and MCP stderr
  behaviour must not change.
