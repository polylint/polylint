//! The export side: a span sanitizer that enforces the privacy contract, and a guard that turns
//! an unreachable collector into one warning instead of a different exit code.

use std::sync::{Arc, Once};
use std::time::Duration;

use opentelemetry::global;
use opentelemetry::trace::{SpanContext, TraceContextExt};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::metrics::Temporality;
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::trace::{SpanData, SpanEvents, SpanExporter, SpanLinks};
use tracing::warn;

/// Span attributes that may leave the process.
///
/// Everything else is dropped, whatever a span carried: `path` on the per-engine spans, a
/// diagnostic title on an error event, and any local added by a future backend. The allow-list is
/// the privacy boundary, so a new field has to be named here deliberately (ADR 0109).
const EXPORTED_ATTRIBUTES: &[&str] = &["engine", "language", "phase", "tool", "kind", "outcome", "command"];

/// The span name `poly-mcp` gives a tool call whose `_meta` may carry a W3C parent.
const MCP_CALL_SPAN: &str = "poly.mcp.tool";

/// Drops every attribute outside the allow-list and all span events, then re-parents an MCP call
/// onto the `traceparent` its request carried.
#[derive(Debug)]
pub(crate) struct SanitizingExporter<E> {
    inner: E,
}

impl<E: SpanExporter> SanitizingExporter<E> {
    pub(crate) fn new(inner: E) -> Self {
        Self { inner }
    }
}

impl<E: SpanExporter> SpanExporter for SanitizingExporter<E> {
    async fn export(&self, mut batch: Vec<SpanData>) -> OTelSdkResult {
        for span in &mut batch {
            sanitize(span);
        }
        self.inner.export(batch).await
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

fn sanitize(span: &mut SpanData) {
    reparent_mcp_call(span);
    span.attributes
        .retain(|attribute| EXPORTED_ATTRIBUTES.contains(&attribute.key.as_str()));
    // Events are log lines: a line can quote a path or a diagnostic message. They are not part of
    // the documented span surface, so none is exported.
    span.events = SpanEvents::default();
    span.links = SpanLinks::default();
}

/// Make an MCP call span a child of the caller's W3C trace.
///
/// `poly-mcp` cannot set an OpenTelemetry parent itself without linking the SDK, so it records
/// the request's `traceparent`/`tracestate` as span fields. Rewriting the exported span here keeps
/// that crate exporter-free and makes the re-parenting work for every exporter.
fn reparent_mcp_call(span: &mut SpanData) {
    if span.name != MCP_CALL_SPAN {
        return;
    }
    let Some(traceparent) = attribute(span, "traceparent") else {
        return;
    };
    let mut carrier = std::collections::HashMap::new();
    carrier.insert("traceparent".to_owned(), traceparent);
    if let Some(tracestate) = attribute(span, "tracestate") {
        carrier.insert("tracestate".to_owned(), tracestate);
    }
    let context = global::get_text_map_propagator(|propagator| propagator.extract(&carrier));
    let parent_span = context.span();
    let parent = parent_span.span_context();
    if !parent.is_valid() {
        return;
    }
    let own = span.span_context.clone();
    span.span_context = SpanContext::new(
        parent.trace_id(),
        own.span_id(),
        parent.trace_flags(),
        false,
        parent.trace_state().clone(),
    );
    span.parent_span_id = parent.span_id();
    span.parent_span_is_remote = true;
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find_map(|attribute| (attribute.key.as_str() == key).then(|| attribute.value.as_str().into_owned()))
}

/// Wraps an exporter so a failed export is reported once and never propagated: the collector is
/// observability infrastructure, and an unreachable one must not change a lint run's verdict.
#[derive(Debug)]
pub(crate) struct GuardedExporter<E> {
    inner: E,
}

impl<E: SpanExporter> GuardedExporter<E> {
    pub(crate) fn new(inner: E) -> Self {
        Self { inner }
    }
}

impl<E: SpanExporter> SpanExporter for GuardedExporter<E> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        match self.inner.export(batch).await {
            Ok(()) => Ok(()),
            Err(error) => {
                warn_once(&error);
                Ok(())
            }
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        match self.inner.force_flush() {
            Ok(()) => Ok(()),
            Err(error) => {
                warn_once(&error);
                Ok(())
            }
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        match self.inner.shutdown_with_timeout(timeout) {
            Ok(()) => Ok(()),
            Err(error) => {
                warn_once(&error);
                Ok(())
            }
        }
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

fn warn_once(error: &OTelSdkError) {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        warn!(%error, "OpenTelemetry export failed; tracing and metrics are dropped for this run");
    });
}

/// Runs an exporter's future on a Tokio runtime when the transport needs one.
///
/// The OTLP gRPC transport is Tonic, which needs a Tokio reactor; the SDK's batch processor calls
/// the exporter from its own plain thread, where there is none. An exporter built for HTTP keeps
/// `runtime: None` and is polled directly, because the blocking HTTP client must not run inside a
/// Tokio runtime.
pub(crate) struct RuntimeExporter<E> {
    inner: E,
    runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl<E: std::fmt::Debug> std::fmt::Debug for RuntimeExporter<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeExporter")
            .field("inner", &self.inner)
            .field("grpc", &self.runtime.is_some())
            .finish()
    }
}

impl<E> RuntimeExporter<E> {
    pub(crate) fn new(inner: E, runtime: Option<Arc<tokio::runtime::Runtime>>) -> Self {
        Self { inner, runtime }
    }
}

impl<E: SpanExporter> SpanExporter for RuntimeExporter<E> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let future = self.inner.export(batch);
        match &self.runtime {
            // poly: allow[blocking-call-in-async-fn] the SDK batch thread has no Tokio reactor, so block_on there parks no executor
            Some(runtime) => runtime.block_on(future),
            None => future.await,
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

impl<E: PushMetricExporter> PushMetricExporter for RuntimeExporter<E> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        let future = self.inner.export(metrics);
        match &self.runtime {
            // poly: allow[blocking-call-in-async-fn] the SDK batch thread has no Tokio reactor, so block_on there parks no executor
            Some(runtime) => runtime.block_on(future),
            None => future.await,
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.inner.temporality()
    }
}
