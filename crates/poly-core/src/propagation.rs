//! Outbound trace context for the tools a run starts.
//!
//! `poly-core` emits `tracing` only and links no OpenTelemetry crate, so it cannot build a
//! trace context itself. A host that installed an exporter instead installs a **provider** here:
//! a plain function returning the W3C `traceparent`/`tracestate` of the span current on the
//! calling thread. Every subprocess started through [`crate::tool_run`] then receives those two
//! variables, so a tool that exports its own telemetry joins the same trace (ADR 0109).
//!
//! With no provider the hook costs one `OnceLock` read per tool call and the child environment is
//! exactly what it was before.

use std::process::Command;
use std::sync::OnceLock;

/// A host's answer for the current span: `traceparent`, and `tracestate` when there is one.
pub type TraceContext = Option<(String, Option<String>)>;

type Provider = fn() -> TraceContext;

static PROVIDER: OnceLock<Provider> = OnceLock::new();

/// Install the process's trace-context provider. The first installation wins; a host that starts
/// one exporter per process calls this once, before any run starts.
pub fn install(provider: fn() -> TraceContext) {
    let _ = PROVIDER.set(provider);
}

/// The trace context of the calling thread's current span, when a provider is installed and the
/// span has a valid context.
#[must_use]
pub fn current() -> TraceContext {
    PROVIDER.get().and_then(|provider| provider())
}

/// Add the current trace context to `command`'s environment, if there is one.
pub(crate) fn inject(command: &mut Command) {
    if let Some((traceparent, tracestate)) = current() {
        command.env("TRACEPARENT", traceparent);
        if let Some(tracestate) = tracestate {
            command.env("TRACESTATE", tracestate);
        }
    }
}
