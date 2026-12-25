//! The OpenTelemetry pipeline: one SDK tracer and meter provider, built from the standard
//! `OTEL_*` variables, plus the spans and instruments the rest of the CLI records.

mod export;
mod metrics;

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use opentelemetry::global;
use opentelemetry::metrics::MeterProvider as _;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Config as SdkTraceConfig, SdkTracer, SdkTracerProvider};
use opentelemetry_sdk::{Resource, metrics::SdkMeterProvider};
use poly_core::{FormatRun, LintRun, RunOptions};
use tracing::Span;
use tracing_opentelemetry::{OpenTelemetryLayer, OpenTelemetrySpanExt};
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

use self::export::{GuardedExporter, RuntimeExporter, SanitizingExporter};
use self::metrics::{Metrics, RunCounters};

/// The service name used when neither `OTEL_SERVICE_NAME` nor
/// `OTEL_RESOURCE_ATTRIBUTES["service.name"]` names one.
const DEFAULT_SERVICE_NAME: &str = "poly";

/// The SDK's own shutdown default, kept explicit so the two exit paths read side by side.
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// What the interrupt path waits for a flush. Ctrl-C is the user asking to stop now; a collector
/// that cannot take the spans within this bound loses them, and the process still exits.
const INTERRUPT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Everything a process needs to flush at exit.
struct Global {
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
    metrics: Metrics,
}

static STATE: OnceLock<Option<Global>> = OnceLock::new();

/// Whether export is configured. Only the endpoint turns it on: a binary built with the feature
/// but deployed without one stays silent.
fn requested() -> bool {
    if std::env::var("OTEL_SDK_DISABLED").is_ok_and(|value| value.eq_ignore_ascii_case("true")) {
        return false;
    }
    ["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "OTEL_EXPORTER_OTLP_ENDPOINT"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Whether a signal selects OTLP over gRPC, the one transport that needs a Tokio reactor.
fn protocol_is_grpc(signal: &str) -> bool {
    std::env::var(signal)
        .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_PROTOCOL"))
        .is_ok_and(|protocol| protocol.trim().eq_ignore_ascii_case("grpc"))
}

fn runtime_for(
    grpc: bool,
    runtime: Option<std::sync::Arc<tokio::runtime::Runtime>>,
) -> Option<std::sync::Arc<tokio::runtime::Runtime>> {
    runtime.filter(|_| grpc)
}

fn resource() -> Resource {
    let name = std::env::var("OTEL_SERVICE_NAME")
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            std::env::var("OTEL_RESOURCE_ATTRIBUTES").ok().and_then(|raw| {
                raw.split(',')
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(key, _)| key.trim() == "service.name")
                    .map(|(_, value)| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            })
        })
        .unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_owned());
    Resource::builder().with_service_name(name).build()
}

/// Build the providers once. A build failure leaves export off rather than failing the run.
// poly: allow[function-too-long] one-time provider setup whose runtime guards must stay in a single scope
fn build() -> Option<Global> {
    if !requested() {
        return None;
    }
    global::set_text_map_propagator(TraceContextPropagator::new());
    let resource = resource();
    let traces_grpc = protocol_is_grpc("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL");
    let metrics_grpc = protocol_is_grpc("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL");
    let runtime = if traces_grpc || metrics_grpc {
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
        {
            Ok(runtime) => Some(std::sync::Arc::new(runtime)),
            Err(error) => {
                tracing::warn!(%error, "OpenTelemetry gRPC runtime unavailable; telemetry is off");
                return None;
            }
        }
    } else {
        None
    };
    // Tonic's lazy channel is created here and spawns its connection task onto the runtime the
    // builder is entered in. Without this the build panics with "no reactor running". Each signal
    // enters it only when its own protocol is gRPC, so the blocking HTTP client never builds (or
    // runs) inside a Tokio context.
    let _span_runtime = if traces_grpc {
        runtime.as_ref().map(|runtime| runtime.enter())
    } else {
        None
    };
    let span_exporter = match opentelemetry_otlp::SpanExporter::builder().build() {
        Ok(exporter) => GuardedExporter::new(SanitizingExporter::new(RuntimeExporter::new(
            exporter,
            runtime_for(traces_grpc, runtime.clone()),
        ))),
        Err(error) => {
            tracing::warn!(%error, "OpenTelemetry span exporter unavailable; telemetry is off");
            return None;
        }
    };
    let tracer_provider = SdkTracerProvider::builder()
        // `Config::default()` is the SDK's own env parser for `OTEL_TRACES_SAMPLER` and
        // `OTEL_TRACES_SAMPLER_ARG` (including the ratio samplers' argument), so the documented
        // variables are honoured instead of only the `parentbased_always_on` default.
        .with_sampler(SdkTraceConfig::default().sampler)
        .with_batch_exporter(span_exporter)
        .with_resource(resource.clone())
        .build();
    drop(_span_runtime);
    let _metric_runtime = if metrics_grpc {
        runtime.as_ref().map(|runtime| runtime.enter())
    } else {
        None
    };
    let meter_provider = match opentelemetry_otlp::MetricExporter::builder().build() {
        Ok(exporter) => SdkMeterProvider::builder()
            .with_periodic_exporter(RuntimeExporter::new(
                exporter,
                runtime_for(metrics_grpc, runtime.clone()),
            ))
            .with_resource(resource)
            .build(),
        Err(error) => {
            tracing::warn!(%error, "OpenTelemetry metric exporter unavailable; metrics are off");
            SdkMeterProvider::builder().with_resource(resource).build()
        }
    };
    let metrics = Metrics::new(meter_provider.meter("poly"));
    poly_core::propagation::install(current_trace_context);
    tracing::debug!(
        service = %std::env::var("OTEL_SERVICE_NAME").unwrap_or_default(),
        "OpenTelemetry export enabled"
    );
    Some(Global {
        tracer_provider,
        meter_provider,
        metrics,
    })
}

/// Build the pipeline if an endpoint asks for it. Idempotent.
pub(crate) fn init() {
    STATE.get_or_init(build);
}

fn state() -> Option<&'static Global> {
    init();
    STATE.get().and_then(Option::as_ref)
}

/// Whether this process is exporting. Test-only: a run never branches on it.
#[cfg(test)]
pub(crate) fn status() -> bool {
    state().is_some()
}

/// Flush and stop both providers. Called on every exit path, including a failed run; a second
/// call is a no-op.
pub(crate) fn shutdown() {
    flush(DEFAULT_SHUTDOWN_TIMEOUT);
}

/// [`shutdown`] for the interrupt path: bound the flush so Ctrl-C exits promptly even when the
/// collector is slow or unreachable.
pub(crate) fn shutdown_interrupted() {
    flush(INTERRUPT_SHUTDOWN_TIMEOUT);
}

fn flush(timeout: Duration) {
    if let Some(Some(global)) = STATE.get() {
        // Export errors are logged once by the guarded exporter and deliberately do not reach the
        // exit code.
        let _ = global.meter_provider.shutdown_with_timeout(timeout);
        let _ = global.tracer_provider.shutdown_with_timeout(timeout);
    }
}

/// The tracing-opentelemetry layer, when export is active.
pub(crate) fn otel_layer<S>() -> Option<OpenTelemetryLayer<S, SdkTracer>>
where
    S: tracing::Subscriber + for<'span> LookupSpan<'span>,
{
    let global = state()?;
    let tracer = global.tracer_provider.tracer("poly");
    Some(
        tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_location(false)
            .with_threads(false)
            .with_target(false)
            .with_level(false),
    )
}

/// A layer that records the metric-shaped events `poly-core` and `poly-mcp` emit.
pub(crate) fn event_layer<S>() -> Option<impl Layer<S>>
where
    S: tracing::Subscriber,
{
    let global = state()?;
    Some(metrics::EventLayer::new(global.metrics.clone()))
}

/// The run's root span, parented by the environment's W3C `TRACEPARENT` when one is valid.
pub(crate) fn root_span(name: &'static str) -> Option<Span> {
    state()?;
    let span = tracing::info_span!("run", "otel.name" = name);
    if let Some(parent) = environment_context() {
        // A failed `set_parent` means the span already started; the run still proceeds, just as a
        // new root. Nothing about a bad trace header may fail a lint run.
        let _ = span.set_parent(parent);
    }
    Some(span)
}

/// The OpenTelemetry context in the environment's `TRACEPARENT`/`TRACESTATE`, when valid.
fn environment_context() -> Option<opentelemetry::Context> {
    let traceparent = std::env::var("TRACEPARENT").ok()?.trim().to_owned();
    if traceparent.is_empty() {
        return None;
    }
    let mut carrier = std::collections::HashMap::new();
    carrier.insert("traceparent".to_owned(), traceparent);
    if let Ok(tracestate) = std::env::var("TRACESTATE") {
        carrier.insert("tracestate".to_owned(), tracestate);
    }
    let context = global::get_text_map_propagator(|propagator| propagator.extract(&carrier));
    context.span().span_context().is_valid().then_some(context)
}

/// The W3C context of the span current on this thread, for `poly_core::propagation`.
fn current_trace_context() -> poly_core::propagation::TraceContext {
    let context = Span::current().context();
    let mut carrier = std::collections::HashMap::new();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&context, &mut carrier);
    });
    carrier
        .remove("traceparent")
        .map(|traceparent| (traceparent, carrier.remove("tracestate")))
}

/// Install a pipeline over `exporter` instead of OTLP, for the span-shape tests.
///
/// The real pipeline and this one share the sanitizer, the re-parenting and the propagation
/// provider, so what the test inspects is what an OTLP collector would receive.
#[cfg(test)]
pub(crate) fn install_for_test<E: opentelemetry_sdk::trace::SpanExporter + 'static>(exporter: E) {
    global::set_text_map_propagator(TraceContextPropagator::new());
    let tracer_provider = SdkTracerProvider::builder()
        .with_simple_exporter(SanitizingExporter::new(exporter))
        .build();
    let meter_provider = SdkMeterProvider::builder().build();
    let metrics = Metrics::new(meter_provider.meter("poly"));
    let _ = STATE.set(Some(Global {
        tracer_provider,
        meter_provider,
        metrics,
    }));
    poly_core::propagation::install(current_trace_context);
}

/// Start one run's telemetry, installing the events sink and timings collection it needs.
pub(crate) fn begin_run(kind: &'static str, opts: &mut RunOptions) -> Option<RunGuard> {
    let global = state()?;
    let counters = std::sync::Arc::new(RunCounters::default());
    opts.events = Some(counters.clone());
    // Engine durations come from the run's own timings. Only a telemetry-enabled run pays for
    // collecting them.
    opts.timings = true;
    Some(RunGuard {
        started: Instant::now(),
        kind,
        outcome: std::cell::Cell::new("error"),
        counters,
        metrics: global.metrics.clone(),
    })
}

/// One run's metrics handle; records its wall time when it drops, whatever path left it.
pub(crate) struct RunGuard {
    started: Instant,
    kind: &'static str,
    outcome: std::cell::Cell<&'static str>,
    counters: std::sync::Arc<RunCounters>,
    metrics: Metrics,
}

impl RunGuard {
    pub(crate) fn finish_lint(&mut self, run: &LintRun, outcome: &'static str) {
        self.record_engines(run.timings.as_ref());
        self.record_findings(run);
        self.record_cache();
        self.outcome.set(outcome);
    }

    pub(crate) fn finish_fmt(&mut self, run: &FormatRun, outcome: &'static str) {
        self.record_engines(run.timings.as_ref());
        self.record_cache();
        self.outcome.set(outcome);
    }

    fn record_engines(&self, timings: Option<&poly_core::timings::TimingsReport>) {
        let Some(timings) = timings else {
            return;
        };
        for engine in &timings.engines {
            self.metrics.engine(engine.engine, engine.calls, engine.wall);
        }
    }

    fn record_findings(&self, run: &LintRun) {
        for result in &run.results {
            for diagnostic in &result.diagnostics {
                self.metrics
                    .finding(diagnostic.engine.as_str(), severity_label(diagnostic.severity));
            }
        }
    }

    fn record_cache(&self) {
        self.metrics.cache("hit", self.counters.hits());
        self.metrics.cache("miss", self.counters.misses());
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.metrics.run(self.kind, self.outcome.get(), self.started.elapsed());
    }
}

fn severity_label(severity: poly_core::Severity) -> &'static str {
    match severity {
        poly_core::Severity::Error => "error",
        poly_core::Severity::Warning => "warning",
        poly_core::Severity::Info => "info",
        poly_core::Severity::Hint => "hint",
    }
}
