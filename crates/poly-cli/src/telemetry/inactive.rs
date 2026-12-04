//! The no-`otel` stubs: the same signatures, no dependency and no work.

/// Nothing to install without the feature.
pub(crate) fn init() {}

/// Nothing to flush without the feature.
pub(crate) fn shutdown() {}

/// Nothing to flush without the feature.
pub(crate) fn shutdown_interrupted() {}

/// No exporter means no span factory: callers get `None` and enter nothing.
pub(crate) fn root_span(_name: &'static str) -> Option<tracing::Span> {
    None
}
