//! The documented metric set.
//!
//! Every instrument is created once per process from the OTLP meter. Attributes are
//! low-cardinality names (`engine`, `tool`, `kind`, `severity`, `outcome`, `command`) and never a
//! path, a diagnostic message or source text. Tool and component metrics arrive as the
//! `poly.telemetry` debug events the libraries emit; run, engine, findings and cache metrics are
//! recorded from a run's own report.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter};
use poly_core::runner::FileOutcome;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

/// The instruments the CLI records.
#[derive(Clone, Debug)]
pub(crate) struct Metrics {
    run_duration: Histogram<f64>,
    engine_duration: Histogram<f64>,
    engine_files: Counter<u64>,
    findings: Counter<u64>,
    cache_operations: Counter<u64>,
    tool_duration: Histogram<f64>,
    tool_timeouts: Counter<u64>,
    tool_failures: Counter<u64>,
    component_downloads: Counter<u64>,
    component_verifications: Counter<u64>,
}

impl Metrics {
    pub(crate) fn new(meter: Meter) -> Self {
        Self {
            run_duration: meter
                .f64_histogram("poly.run.duration")
                .with_unit("s")
                .with_description("Wall time of one poly run, per command and outcome")
                .build(),
            engine_duration: meter
                .f64_histogram("poly.engine.duration")
                .with_unit("s")
                .with_description("Wall time an engine spent in one run")
                .build(),
            engine_files: meter
                .u64_counter("poly.engine.files")
                .with_description("Engine calls that ran in a run")
                .build(),
            findings: meter
                .u64_counter("poly.findings")
                .with_description("Findings a lint run reported, by engine and severity")
                .build(),
            cache_operations: meter
                .u64_counter("poly.cache.operations")
                .with_description("Per-file result-cache outcomes")
                .build(),
            tool_duration: meter
                .f64_histogram("poly.tool.duration")
                .with_unit("s")
                .with_description("Wall time of one subprocess tool call")
                .build(),
            tool_timeouts: meter
                .u64_counter("poly.tool.timeouts")
                .with_description("Subprocess tool calls killed at their deadline")
                .build(),
            tool_failures: meter
                .u64_counter("poly.tool.failures")
                .with_description("Subprocess tool calls that could not run")
                .build(),
            component_downloads: meter
                .u64_counter("poly.component.downloads")
                .with_description("Component downloads, by result")
                .build(),
            component_verifications: meter
                .u64_counter("poly.component.verifications")
                .with_description("Component archive verifications, by result")
                .build(),
        }
    }

    pub(crate) fn run(&self, command: &str, outcome: &str, elapsed: Duration) {
        self.run_duration.record(
            elapsed.as_secs_f64(),
            &[
                KeyValue::new("command", command.to_owned()),
                KeyValue::new("outcome", outcome.to_owned()),
            ],
        );
    }

    pub(crate) fn engine(&self, engine: &str, calls: u64, wall: Duration) {
        let attributes = [KeyValue::new("engine", engine.to_owned())];
        self.engine_duration.record(wall.as_secs_f64(), &attributes);
        self.engine_files.add(calls, &attributes);
    }

    pub(crate) fn finding(&self, engine: &str, severity: &str) {
        self.findings.add(
            1,
            &[
                KeyValue::new("engine", engine.to_owned()),
                KeyValue::new("severity", severity.to_owned()),
            ],
        );
    }

    pub(crate) fn cache(&self, outcome: &str, count: u64) {
        self.cache_operations
            .add(count, &[KeyValue::new("outcome", outcome.to_owned())]);
    }

    fn tool(&self, tool: &str, kind: &str, outcome: &str, wall: Duration) {
        let attributes = [
            KeyValue::new("tool", tool.to_owned()),
            KeyValue::new("kind", kind.to_owned()),
            KeyValue::new("outcome", outcome.to_owned()),
        ];
        self.tool_duration.record(wall.as_secs_f64(), &attributes);
        match outcome {
            "timeout" => self.tool_timeouts.add(1, &[KeyValue::new("tool", tool.to_owned())]),
            "failed" => self.tool_failures.add(1, &[KeyValue::new("tool", tool.to_owned())]),
            _ => {}
        }
    }

    fn component(&self, component: &str, outcome: &str) {
        let component = KeyValue::new("component", component.to_owned());
        match outcome {
            "installed" => {
                self.component_downloads
                    .add(1, &[component.clone(), KeyValue::new("outcome", "success")]);
                self.component_verifications
                    .add(1, &[component, KeyValue::new("outcome", "success")]);
            }
            "download_failed" => {
                self.component_downloads
                    .add(1, &[component, KeyValue::new("outcome", "failure")]);
            }
            "verify_failed" => {
                self.component_verifications
                    .add(1, &[component, KeyValue::new("outcome", "failure")]);
            }
            "present" => {
                self.component_verifications
                    .add(1, &[component, KeyValue::new("outcome", "success")]);
            }
            _ => {}
        }
    }
}

/// Cache outcomes for one run, observed through the run's own events sink. No path is kept.
#[derive(Debug, Default)]
pub(crate) struct RunCounters {
    hits: AtomicU64,
    misses: AtomicU64,
}

impl RunCounters {
    pub(crate) fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub(crate) fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

impl poly_core::RunEvents for RunCounters {
    fn file_done(&self, _file: &std::path::Path, outcome: FileOutcome<'_>) {
        match outcome {
            FileOutcome::Cached => self.hits.fetch_add(1, Ordering::Relaxed),
            // A miss is a lookup that ran and did not answer; a file checked without a lookup
            // (`--no-cache`, `[cache] enabled = false`, a failed stat) is `Uncached`.
            FileOutcome::Checked => self.misses.fetch_add(1, Ordering::Relaxed),
            FileOutcome::Uncached | FileOutcome::Skipped(_) | FileOutcome::Errored => 0,
        };
    }
}

/// Turns `poly.telemetry` debug events into instruments.
pub(crate) struct EventLayer {
    metrics: Metrics,
}

impl EventLayer {
    pub(crate) fn new(metrics: Metrics) -> Self {
        Self { metrics }
    }
}

impl<S: Subscriber> Layer<S> for EventLayer {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() != poly_core::telemetry::TARGET {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let Some(metric) = fields.text("metric") else {
            return;
        };
        match metric {
            "tool" => {
                let (Some(tool), Some(kind), Some(outcome)) =
                    (fields.text("tool"), fields.text("kind"), fields.text("outcome"))
                else {
                    return;
                };
                self.metrics.tool(tool, kind, outcome, fields.seconds());
            }
            "component" => {
                let (Some(component), Some(outcome)) = (fields.text("component"), fields.text("outcome")) else {
                    return;
                };
                self.metrics.component(component, outcome);
            }
            "run" => {
                let (Some(command), Some(outcome)) = (fields.text("command"), fields.text("outcome")) else {
                    return;
                };
                self.metrics.run(command, outcome, fields.seconds());
            }
            _ => {}
        }
    }
}

/// The values of one event's fields.
#[derive(Default)]
struct Fields {
    text: VecDeque<(String, String)>,
    duration_ms: Option<f64>,
}

impl Fields {
    fn text(&self, name: &str) -> Option<&str> {
        self.text
            .iter()
            .find_map(|(field, value)| (field == name).then_some(value.as_str()))
    }

    fn seconds(&self) -> Duration {
        Duration::from_secs_f64(self.duration_ms.unwrap_or_default() / 1000.0)
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.text.push_back((field.name().to_owned(), value.to_owned()));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "duration_ms" {
            self.duration_ms = Some(value);
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "duration_ms" {
            self.duration_ms = Some(value as f64);
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "duration_ms" {
            self.duration_ms = Some(value as f64);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        // Only a fallback: the events use `str` and `f64` fields, so this is never the hot path.
        if field.name() == "duration_ms" {
            return;
        }
        self.text.push_back((field.name().to_owned(), format!("{value:?}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poly_core::RunEvents as _;

    #[test]
    fn a_file_checked_without_a_lookup_is_not_a_cache_miss() {
        let counters = RunCounters::default();
        counters.file_done(std::path::Path::new("checked.rs"), FileOutcome::Checked);
        counters.file_done(std::path::Path::new("uncached.rs"), FileOutcome::Uncached);
        counters.file_done(std::path::Path::new("cached.rs"), FileOutcome::Cached);
        counters.file_done(std::path::Path::new("generated.rs"), FileOutcome::Skipped("generated"));

        assert_eq!(counters.misses(), 1, "only the lookup that missed is a miss");
        assert_eq!(counters.hits(), 1);
    }
}
