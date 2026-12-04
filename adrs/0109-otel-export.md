# 0109 — Opt-In OpenTelemetry Export Lives in the CLI

- Status: Accepted
- Date: 2026-12-03
- Related: ADR 0014, ADR 0083, ADR 0099, ADR 0101, ADR 0103

## Context

A run already emits `tracing` spans (one per phase, per engine call and per file's engine work) and
`RunEvents` (a file outcome, a phase boundary, the findings a file kept). None of it leaves the
process. A host that runs `poly` unattended — a CI step, a pre-commit hook on a build host, `poly
mcp` under a supervisor — cannot send a run to the collector it already operates, join a lint run
to the trace of the job that started it, or see which engine or tool a slow run spent time in.

Linking an exporter into the engine library would put the OpenTelemetry SDK and its transport
stack (tonic, reqwest, prost, rustls) into every embedder and into the released core binary, which
is distributed as a small, dependency-light CLI. It would also make the library's dependency
surface change with a deployment choice that belongs to one binary.

## Decision

- **The exporter is a `poly-cli` cargo feature, `otel`, off by default.** `poly-core`,
  `poly-engine-api`, `poly-host-services`, `poly-component-host` and `poly-mcp` keep emitting
  `tracing` and never depend on `opentelemetry*`. A build without the feature has no OpenTelemetry
  crate in its tree.
- **Export is opt-in at runtime as well as build time.** The pipeline starts only when
  `OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set and non-empty.
  Configuration is the standard environment: `OTEL_SERVICE_NAME` (default `poly`),
  `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_EXPORTER_OTLP_*_PROTOCOL` (`grpc` or `http/protobuf`),
  headers, timeout, sampler and `OTEL_SDK_DISABLED`. There are no new CLI flags.
- **One registry, two layers.** The `tracing-opentelemetry` layer and a metrics-event layer sit
  beside the `fmt` layer in one `tracing_subscriber::registry`. The OpenTelemetry layer exports
  spans with location, thread and target attributes disabled; a metrics layer converts the
  `poly.telemetry` debug events the libraries emit into instruments.
- **Span ownership stays in the library.** `tool_run` opens a `tool` span around each subprocess
  call, and the runner captures the run's root span and enters it on its workers and its per-item
  loop. A `tracing` span is thread-local, so this is what makes one exported tree instead of a
  forest of roots. None of it needs an exporter to compile.
- **A span-field seam for MCP parenting, repaired at the exporter.** `poly-mcp` cannot set an
  OpenTelemetry parent without linking the SDK, so it records the request's `_meta.traceparent`
  and `tracestate` as fields on its call span. The exporter rewrites that span's trace id and
  parent id before it leaves the process. This keeps the MCP crate exporter-free and works for
  every exporter, including the test one.
- **Outbound propagation through a core hook.** `poly-core::propagation` holds one installed
  function returning the W3C context of the current span; `tool_run` adds `TRACEPARENT` and
  `TRACESTATE` to the child environment before it builds the `ToolInvocation`, so both the local
  executor and a host's own executor pass them on. The CLI installs the function; a library
  embedder that installs no exporter gets the unchanged environment.
- **The exporter is a privacy boundary, not just a transport.** A wrapping `SpanExporter`
  allow-lists span attributes (`engine`, `language`, `phase`, `tool`, `kind`, `outcome`,
  `command`), drops every span event and link, and therefore drops the per-engine `path` field and
  anything a future backend adds. `tool` is a bounded identity — a catalog tool or binary name,
  never the executable path a call site resolved — because a pinned download's path can contain a
  home directory. Metrics carry the documented low-cardinality names only. No span or metric
  attribute carries a file path, a diagnostic message or source text.
- **A failed export is observability noise, not a run failure.** A guarded exporter logs exactly
  one `warn` on the first error and returns success to the SDK; `shutdown` is called on every exit
  path (including Ctrl-C) and its result is ignored. The exit code, findings and stdout report are
  those of an unexported run.
- **Inbound `TRACEPARENT` parents the run root.** The CLI extracts the W3C context from
  `TRACEPARENT`/`TRACESTATE` and sets it as the root span's parent. An invalid header is ignored;
  the run still starts a new trace.

## Consequences

- Good, because no embedder, core build or library user pays for the SDK, its async runtime or its
  TLS stack unless they build the CLI with the feature.
- Good, because an operator can turn export on from the environment without a poly release or a
  config change, and a binary that shipped with the feature stays silent on a host with no
  endpoint.
- Good, because the privacy allow-list is enforced at the one place data leaves the process, so a
  new span field cannot leak a path by accident.
- Good, because tool and component metrics reuse the debug events the libraries already emit,
  without a second instrumentation API or a runtime dependency below `poly-cli`.
- Bad, because a run with telemetry asks for per-run timings collection it would otherwise skip;
  this is a small per-engine-call cost on a path that is already doing real work, and only when an
  endpoint is configured.
- Bad, because a host that replaces the `ToolExecutor` owns the propagation from that point: poly
  puts `TRACEPARENT` on the invocation it hands over, but a remote executor must forward it.
- Neutral, because an MCP call served by the downloaded `mcp` component cannot yet carry
  `_meta.traceparent` across the component ABI. The in-process server (the default build) does;
  the component path is a documented follow-up rather than a silent claim.

## Alternatives considered

- **Link the OpenTelemetry SDK into `poly-core`.** Rejected: every embedder and the released core
  binary would carry the SDK, its async runtime and its TLS stack for a deployment choice that
  belongs to one binary.
- **Export from a wrapper process around `poly`.** Rejected: a wrapper sees one process boundary,
  not per-engine, per-tool or per-MCP-call spans, and cannot join a run to an inbound
  `TRACEPARENT` without re-implementing the pipeline.
- **Build traces from the existing JSON/TOON report.** Rejected: a report holds per-file results,
  not span timing or hierarchy; it cannot show which engine or tool a slow run waited on.
- **Instrument only the MCP server.** Rejected: `poly lint` and `poly fmt` runs, and the
  subprocess tools they start, would export nothing.
- **Add CLI flags for exporter configuration.** Rejected: operators already configure collectors
  with the standard `OTEL_*` environment, and a second surface would need its own precedence
  rules. Environment-only keeps the CLI surface unchanged.
- **Put a span-field seam in every library that needs parenting.** Rejected: the exporter
  re-parents the one span that carries the fields (MCP), so the crates stay exporter-free and
  the seam is a field on a span rather than a new dependency edge.

## Out of scope

- **Log export.** Only traces and metrics. The text/json log subscriber is unchanged, and exporting
  log records would put diagnostic messages into the collector, against the privacy rule here.
- **Passing trace context over the component ABI.** The in-process MCP server parents its calls
  from `_meta`; the downloaded component would need a field in the frontend wire types and a host
  hop.
- **A global sampler or span processor a user can code against.** The standard environment
  variables are the whole surface; there is no plugin API.
- **Per-file spans in the default tracing output.** The existing `engine` span keeps its `path`
  field for local debugging; only the exporter drops it.
