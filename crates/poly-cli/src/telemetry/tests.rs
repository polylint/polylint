//! End-to-end span assertions over an in-memory exporter.
//!
//! The exporter receives exactly what the OTLP exporter would send: the same sanitizer and the
//! same MCP re-parenting sit in front of it. One test owns the process-wide subscriber and the
//! environment variables it sets, so it is deliberately a single test.

use std::ffi::OsString;
use std::sync::{Arc, Mutex};

use opentelemetry::trace::{SpanId, TraceId};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};
use poly_config::trust::TrustMode;
use poly_engine_api::tool_executor::{RunContextToolsExt, ToolExecutor, ToolInvocation, ToolOutput};
use tracing_subscriber::prelude::*;

/// The caller's W3C trace: trace `0af7…`, parent span `00f0…`.
const PARENT_TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";

#[derive(Debug, Clone, Default)]
struct RecordingExporter(Arc<Mutex<Vec<SpanData>>>);

impl RecordingExporter {
    fn spans(&self) -> Vec<SpanData> {
        self.0.lock().expect("recording exporter").clone()
    }
}

impl SpanExporter for RecordingExporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        self.0.lock().expect("recording exporter").extend(batch);
        Ok(())
    }
}

/// One recorded call: its environment and whether it was the lint invocation.
#[derive(Debug)]
struct Call {
    env: Vec<(OsString, Option<OsString>)>,
    lint: bool,
}

/// Sets `TRACEPARENT` and clears `TRACESTATE` for its lifetime, restoring both on drop so a
/// failed assertion cannot leave the process's environment changed for the tests after it.
struct TraceEnv {
    traceparent: Option<OsString>,
    tracestate: Option<OsString>,
}

impl TraceEnv {
    fn enter(traceparent: &str) -> Self {
        let previous = Self {
            traceparent: std::env::var_os("TRACEPARENT"),
            tracestate: std::env::var_os("TRACESTATE"),
        };
        // SAFETY: this test is the only one in the binary that reads or writes these variables,
        // and the guard restores them on the way out, including when an assertion unwinds.
        unsafe {
            std::env::set_var("TRACEPARENT", traceparent);
            std::env::remove_var("TRACESTATE");
        }
        previous
    }
}

impl Drop for TraceEnv {
    fn drop(&mut self) {
        let traceparent = self.traceparent.take();
        let tracestate = self.tracestate.take();
        // SAFETY: see `enter`.
        unsafe {
            match traceparent {
                Some(value) => std::env::set_var("TRACEPARENT", value),
                None => std::env::remove_var("TRACEPARENT"),
            }
            match tracestate {
                Some(value) => std::env::set_var("TRACESTATE", value),
                None => std::env::remove_var("TRACESTATE"),
            }
        }
    }
}

/// A tool executor that answers probes with a plausible version and records every call's
/// environment, so the test sees the `TRACEPARENT` a real child would receive.
#[derive(Debug, Default)]
struct CannedTool {
    calls: Mutex<Vec<Call>>,
}

impl ToolExecutor for CannedTool {
    fn run(&self, call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        let args: Vec<String> = call.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let lint = args.iter().any(|arg| arg == "--format=json1");
        self.calls.lock().expect("canned tool").push(Call {
            env: call.env.clone(),
            lint,
        });
        if args.iter().any(|arg| arg == "--version") {
            Ok(ToolOutput::exited(0, b"shellcheck 0.10.0\n".to_vec(), Vec::new()))
        } else if lint {
            Ok(ToolOutput::exited(0, br#"{"comments":[]}"#.to_vec(), Vec::new()))
        } else {
            Ok(ToolOutput::exited(0, Vec::new(), Vec::new()))
        }
    }
}

#[test]
fn exports_one_tree_parented_by_traceparent_without_a_path_or_message() {
    let exporter = RecordingExporter::default();
    super::active::install_for_test(exporter.clone());
    assert!(super::active::status(), "the test pipeline is installed");
    let _ = tracing_subscriber::registry()
        .with(super::active::otel_layer())
        .with(super::active::event_layer())
        .try_init();

    let _env = TraceEnv::enter(PARENT_TRACEPARENT);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("bad.py"), "import os\n").expect("python fixture");
    std::fs::write(dir.path().join("script.sh"), "echo hi\n").expect("shell fixture");

    let tool = Arc::new(CannedTool::default());
    let context = Arc::new(
        poly_config::RunContext::builder(TrustMode::Unenforced)
            .tool_executor(tool.clone())
            .build(),
    );
    let mut opts = poly_core::RunOptions {
        context: Some(context),
        ..poly_core::RunOptions::default()
    };

    let root = crate::telemetry::root_span("poly.lint").expect("export is active");
    let entered = root.enter();
    let mut telemetry = crate::telemetry::begin_run("lint", &mut opts);
    let run = poly_core::lint_run(
        &[dir.path().to_path_buf()],
        &poly_core::Config::default(),
        &opts,
        false,
        false,
    )
    .expect("lint run");
    telemetry.finish_lint(&run, "clean");
    drop(telemetry);
    drop(entered);
    drop(root);

    // An MCP call with its own `_meta.traceparent` becomes a child of *that* trace.
    let mcp_traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b8-01";
    let call = tracing::info_span!("poly.mcp.tool", tool = "check", traceparent = mcp_traceparent);
    call.in_scope(|| {});
    drop(call);

    // Other tests in this binary run lint concurrently and their spans arrive at the same
    // process-wide exporter; only this run's trace is under test.
    let all = exporter.spans();
    assert!(!all.is_empty(), "the exporter received spans");
    let root = all
        .iter()
        .find(|span| span.name == "poly.lint")
        .expect("one root span named poly.lint");
    let spans: Vec<SpanData> = all
        .iter()
        .filter(|span| span.span_context.trace_id() == root.span_context.trace_id())
        .cloned()
        .collect();
    assert_root(root);
    let engine_ids = assert_engines(&spans, root);
    assert_tool_parent(&spans, root, &engine_ids, &tool);
    assert_mcp_parent(&all);
    assert_privacy(&all, dir.path());
}

fn assert_root(root: &SpanData) {
    assert_eq!(
        root.parent_span_id,
        SpanId::from_hex("00f067aa0ba902b7").expect("parent id"),
        "the root is parented by TRACEPARENT"
    );
    assert_eq!(
        root.span_context.trace_id(),
        TraceId::from_hex("0af7651916cd43dd8448eb211c80319c").expect("trace id")
    );
}

/// Asserts one span per engine, all under the run, and returns their ids.
fn assert_engines(spans: &[SpanData], root: &SpanData) -> Vec<SpanId> {
    let engines: Vec<&SpanData> = spans.iter().filter(|span| span.name == "engine").collect();
    assert!(engines.len() >= 2, "one span per engine: {}", engines.len());
    for engine in &engines {
        assert_eq!(engine.span_context.trace_id(), root.span_context.trace_id());
        assert!(
            is_descendant(engine, root, spans),
            "engine span {} is not under the run span",
            engine.span_context.span_id()
        );
    }
    engines.iter().map(|span| span.span_context.span_id()).collect()
}

/// The lint call's outbound `TRACEPARENT` names that call's own span, which sits under an engine.
fn assert_tool_parent(spans: &[SpanData], root: &SpanData, engine_ids: &[SpanId], tool: &CannedTool) {
    let calls = tool.calls.lock().expect("canned tool");
    let lint_call = calls.iter().find(|call| call.lint).expect("a shellcheck lint call");
    let traceparent = traceparent_of(&lint_call.env).expect("the lint call received TRACEPARENT");
    let (trace, parent) = ids_of(&traceparent);
    assert_eq!(trace, root.span_context.trace_id(), "the child joins the run's trace");
    let tool_span = spans
        .iter()
        .find(|span| span.name == "tool" && span.span_context.span_id() == parent)
        .expect("TRACEPARENT names the tool call's own span");
    assert!(
        engine_ids.contains(&tool_span.parent_span_id),
        "the tool span is a child of the engine that started it"
    );
}

fn assert_mcp_parent(spans: &[SpanData]) {
    let mcp = spans
        .iter()
        .find(|span| span.name == "poly.mcp.tool")
        .expect("the MCP call is exported");
    assert_eq!(
        mcp.span_context.trace_id(),
        TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").expect("mcp trace")
    );
    assert_eq!(
        mcp.parent_span_id,
        SpanId::from_hex("00f067aa0ba902b8").expect("mcp parent")
    );
}

fn traceparent_of(env: &[(OsString, Option<OsString>)]) -> Option<String> {
    env.iter().find_map(|(name, value)| {
        if name != "TRACEPARENT" {
            return None;
        }
        value.as_ref().map(|value| value.to_string_lossy().into_owned())
    })
}

fn ids_of(traceparent: &str) -> (TraceId, SpanId) {
    let parts: Vec<&str> = traceparent.split('-').collect();
    assert_eq!(parts.len(), 4, "W3C traceparent: {traceparent}");
    (
        TraceId::from_hex(parts[1]).expect("trace id"),
        SpanId::from_hex(parts[2]).expect("parent id"),
    )
}

/// Whether `span` sits anywhere below `root` in the exported tree.
fn is_descendant(span: &SpanData, root: &SpanData, spans: &[SpanData]) -> bool {
    let mut parent = span.parent_span_id;
    while parent != SpanId::INVALID {
        if parent == root.span_context.span_id() {
            return true;
        }
        let Some(ancestor) = spans
            .iter()
            .find(|candidate| candidate.span_context.span_id() == parent)
        else {
            return false;
        };
        parent = ancestor.parent_span_id;
    }
    false
}

/// No exported attribute carries a path, a diagnostic message or source text.
fn assert_privacy(spans: &[SpanData], root: &std::path::Path) {
    let root = root.to_string_lossy();
    for span in spans {
        for attribute in &span.attributes {
            assert_ne!(attribute.key.as_str(), "path", "a span exported a file path");
            let value = attribute.value.as_str();
            assert!(
                !value.contains(root.as_ref()),
                "{} exported a fixture path: {value}",
                span.name
            );
            assert!(
                !value.contains("unused import"),
                "{} exported a diagnostic message: {value}",
                span.name
            );
        }
        assert!(
            span.events.is_empty(),
            "{} exported events, which can quote messages",
            span.name
        );
    }
}
