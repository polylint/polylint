//! Opt-in OpenTelemetry export (the `otel` feature).
//!
//! The libraries stay exporter-free: every span and metric-shaped event originates as `tracing`
//! in `poly-core`, `poly-mcp` and the component host. This module is the only place an
//! OpenTelemetry SDK is linked, and `poly-cli` links none of it unless `--features otel` is
//! selected. Even then export starts only when an OTLP endpoint variable is set, so a binary
//! built for a distribution does not phone home by accident (ADR 0109; `docs/opentelemetry.md`).
//!
//! With the feature off, every function here is a no-op and costs one branch at the call site.

use poly_core::{FormatRun, LintRun, RunOptions};

#[cfg(feature = "otel")]
pub(crate) mod active;

#[cfg(feature = "otel")]
pub(crate) use active::{event_layer, init, otel_layer, root_span, shutdown, shutdown_interrupted};
#[cfg(not(feature = "otel"))]
pub(crate) use inactive::{init, root_span, shutdown, shutdown_interrupted};

#[cfg(not(feature = "otel"))]
mod inactive;

/// One run's telemetry handle: it turns the run's own events and timings into instruments, and
/// records the run's wall time when it drops (so a failed or early-returned run is still timed).
pub struct RunTelemetry {
    #[cfg(feature = "otel")]
    inner: Option<active::RunGuard>,
}

impl RunTelemetry {
    /// Record the engine, finding and cache instruments for a finished lint run, and set the
    /// run's outcome (`clean`, `findings`, `error`).
    pub fn finish_lint(&mut self, run: &LintRun, outcome: &'static str) {
        #[cfg(feature = "otel")]
        if let Some(inner) = self.inner.as_mut() {
            inner.finish_lint(run, outcome);
        }
        #[cfg(not(feature = "otel"))]
        {
            let _ = (run, outcome);
        }
    }

    /// [`finish_lint`](Self::finish_lint) for a format run.
    pub fn finish_fmt(&mut self, run: &FormatRun, outcome: &'static str) {
        #[cfg(feature = "otel")]
        if let Some(inner) = self.inner.as_mut() {
            inner.finish_fmt(run, outcome);
        }
        #[cfg(not(feature = "otel"))]
        {
            let _ = (run, outcome);
        }
    }
}

/// Start timing one run and, when export is active, install the run's `RunEvents` sink and ask
/// the run to collect timings. A run with telemetry off is untouched.
pub fn begin_run(kind: &'static str, opts: &mut RunOptions) -> RunTelemetry {
    #[cfg(feature = "otel")]
    {
        RunTelemetry {
            inner: active::begin_run(kind, opts),
        }
    }
    #[cfg(not(feature = "otel"))]
    {
        let _ = (kind, opts);
        RunTelemetry {}
    }
}

#[cfg(all(test, feature = "otel"))]
mod tests;
