//! Metrics-shaped `tracing` events for the work a run delegates.
//!
//! `poly-core` links no exporter, so it cannot record an OpenTelemetry instrument directly. It
//! emits a debug event on [`TARGET`] with a small, fixed field set instead; a host that installs
//! an exporter turns those events into instruments (ADR 0109). The fields are deliberately
//! low-cardinality — a tool or component name, a kind and an outcome — and never a path, a
//! message or source text.
//!
//! A host that installs no subscriber pays the usual disabled-level cost, and the events are
//! `debug`, so the default text log never prints them.

use std::time::Duration;

/// The `tracing` target a metrics layer filters on.
pub const TARGET: &str = "poly.telemetry";

/// One finished subprocess tool call.
pub fn tool(tool: &str, kind: &str, outcome: &str, elapsed: Duration) {
    tracing::debug!(
        target: TARGET,
        metric = "tool",
        tool,
        kind,
        outcome,
        duration_ms = elapsed.as_secs_f64() * 1000.0,
        "tool call"
    );
}

/// One finished component availability check, download or verification.
pub fn component(component: &str, operation: &str, outcome: &str, elapsed: Duration) {
    tracing::debug!(
        target: TARGET,
        metric = "component",
        component,
        operation,
        outcome,
        duration_ms = elapsed.as_secs_f64() * 1000.0,
        "component operation"
    );
}

/// One finished run the host started outside the CLI's own entry points (`poly mcp`).
pub fn run(command: &str, outcome: &str, elapsed: Duration) {
    tracing::debug!(
        target: TARGET,
        metric = "run",
        command,
        outcome,
        duration_ms = elapsed.as_secs_f64() * 1000.0,
        "run"
    );
}
