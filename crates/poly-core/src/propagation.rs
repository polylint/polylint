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
        match tracestate {
            Some(tracestate) => command.env("TRACESTATE", tracestate),
            // A traceparent without a tracestate is a complete context. Inheriting a stale
            // TRACESTATE would pair the new parent with the previous trace's vendor state.
            None => command.env_remove("TRACESTATE"),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The provider is process-wide and first-install-wins. This test and
    /// [`crate::tool_run`]'s share one provider and agree on its answer, so whichever installs
    /// first leaves both correct.
    const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";

    #[test]
    fn a_context_without_tracestate_sheds_the_inherited_one() {
        install(|| Some((TRACEPARENT.to_owned(), None)));
        let mut command = Command::new("true");
        command.env("TRACESTATE", "vendor=old");
        inject(&mut command);

        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.iter().any(|(name, value)| name.to_str() == Some("TRACEPARENT")
                && value.and_then(|value| value.to_str()) == Some(TRACEPARENT)),
            "the child receives the current traceparent: {envs:?}"
        );
        assert!(
            envs.iter()
                .all(|(name, value)| name.to_str() != Some("TRACESTATE") || value.is_none()),
            "a traceparent with no tracestate must not inherit an old one: {envs:?}"
        );
    }
}
