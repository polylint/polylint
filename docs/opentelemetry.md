# OpenTelemetry export (opt-in)

`poly` can export traces and metrics to an OpenTelemetry collector. The feature is **off by
default**, and a binary built with it stays silent until an OTLP endpoint is configured. The
library crates (`poly-core`, `poly-engine-api`, `poly-host-services`, `poly-component-host`,
`poly-mcp`) never link an OpenTelemetry crate: they emit `tracing` spans and a small set of
debug events, and this crate is the single exporter (ADR 0109).

## Building

```sh
cargo build -p poly-cli --features otel
```

The default build has no `opentelemetry*` crate in its dependency tree:

```sh
cargo tree -p poly-cli | grep opentelemetry   # no output
cargo tree -p poly-cli --features otel | grep opentelemetry
```

The feature adds OTLP over **gRPC** and over **HTTP/protobuf**, selected by the standard
`OTEL_EXPORTER_OTLP_PROTOCOL` / `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` variables. HTTP export uses
rustls; gRPC uses rustls with the bundled webpki roots.

## Turning export on

Export starts only when `OTEL_EXPORTER_OTLP_ENDPOINT` or
`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set and non-empty. There are no `poly` flags for this:
the process environment is the whole configuration surface.

| Variable | Meaning | Default |
| --- | --- | --- |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Collector endpoint for every signal. HTTP appends `/v1/traces` and `/v1/metrics`. | none — export stays off |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Trace-specific endpoint; wins over the generic one. | none |
| `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` | `grpc` or `http/protobuf` for traces. | `http/protobuf` |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | Protocol for every signal when the signal-specific variable is unset. | `http/protobuf` |
| `OTEL_EXPORTER_OTLP_HEADERS` | Comma-separated `k=v` headers sent with every export. | none |
| `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | Trace-specific headers; wins over the generic list. | none |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | Export timeout in milliseconds. | SDK default |
| `OTEL_SERVICE_NAME` | `service.name` resource attribute. | `poly` (or `service.name` from `OTEL_RESOURCE_ATTRIBUTES`) |
| `OTEL_RESOURCE_ATTRIBUTES` | Comma-separated resource attributes appended to every signal. | none |
| `OTEL_TRACES_SAMPLER` | `always_on`, `always_off`, `traceidratio`, or a `parentbased_*` variant. | `parentbased_always_on` |
| `OTEL_TRACES_SAMPLER_ARG` | Ratio for `traceidratio` / `parentbased_traceidratio`. | `1.0` |
| `OTEL_SDK_DISABLED` | `true` disables export even when an endpoint is set. | unset |
| `TRACEPARENT` / `TRACESTATE` | W3C context of the job that started this run; parents the root span. | unset |

## What is exported

### Traces

- One root span per `poly lint` / `poly fmt` run (`poly.lint`, `poly.fmt`). With a valid
  `TRACEPARENT` in the environment, the root is a child of that remote span, so a CI step joins
  the job's trace.
- A child span per engine call (`engine`), nested under the run's phase spans, with `engine` and
  `language` attributes.
- A span per subprocess tool call (`tool`), with `tool`, `kind` and `outcome`. `tool` is a
  bounded identity — the catalog tool or binary name — never the executable path, which can
  contain a home directory.
- A span per MCP tool call (`poly.mcp.tool`). A request whose `_meta` carries `traceparent`
  (and optionally `tracestate`) is exported as a child of that trace. This applies to the
  in-process server (`bundled-mcp`, the default build). The downloaded `mcp` component receives
  the metadata itself, but passing it over the component ABI and back is a follow-up; a call
  served by the component exports as a new root.
- Outbound propagation: a subprocess started by `poly` receives `TRACEPARENT` (and `TRACESTATE`)
  naming that tool call's span, so a tool that exports its own telemetry joins the trace.

### Metrics

| Name | Type | Attributes |
| --- | --- | --- |
| `poly.run.duration` | histogram, seconds | `command` (`lint`, `fmt`, `mcp.check`, `mcp.fix`), `outcome` (`clean`, `findings`, `error`, `ok`) |
| `poly.engine.duration` | histogram, seconds | `engine` |
| `poly.engine.files` | counter | `engine` |
| `poly.findings` | counter | `engine`, `severity` (`error`, `warning`, `info`, `hint`) |
| `poly.cache.operations` | counter | `outcome` (`hit`, `miss`) |
| `poly.tool.duration` | histogram, seconds | `tool`, `kind` (`per_file`, `probe`, `unit`), `outcome` (`ok`, `timeout`, `failed`) |
| `poly.tool.timeouts` | counter | `tool` |
| `poly.tool.failures` | counter | `tool` |
| `poly.component.downloads` | counter | `component`, `outcome` (`success`, `failure`) |
| `poly.component.verifications` | counter | `component`, `outcome` (`success`, `failure`) |

Engine timings come from the run's own timings collection, which the `otel` feature switches on
for the run; a run without telemetry pays nothing for it.

## Privacy

The exporter keeps an **allow-list** of span attributes: `engine`, `language`, `phase`, `tool`,
`kind`, `outcome`, `command`. Everything else is dropped, including the per-engine `path` field,
any future local, and trace-location attributes. Span events are dropped entirely, because a log
line can quote a diagnostic message or a file path; the metrics carry only the low-cardinality
names in the table above. `tool` (in spans and in the `poly.tool.*` metrics) is the tool's bounded
identity — a catalog tool or binary name — even when the call site resolved an executable path for
a pinned download. No span or metric attribute carries a file path, a diagnostic message or
source text.

## Failure behaviour

The collector is observability infrastructure. An unreachable collector, a bad endpoint or a
failed export is logged **once** at `warn` and otherwise ignored: the exit code, the findings and
the report on stdout are exactly those of a run without telemetry. The exporter is flushed on
every exit path, including a failed run and Ctrl-C. A run interrupted by Ctrl-C exports only the
spans that had already ended: the process exits without dropping its root span or its run metric,
so that run appears in the trace as its finished children rather than as a complete run.

## Testing it yourself

Point `poly` at any OTLP-compatible collector (`otelcol`, Jaeger, Tempo, an OpenTelemetry
Collector sidecar) and run:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 poly lint .
```

The test suite asserts the span tree and the privacy boundary through an in-memory exporter
(`crates/poly-cli/src/telemetry/tests.rs`) and the unreachable-collector behaviour through the
real binary and a real OTLP exporter (`crates/poly-cli/tests/otel_export.rs`).
