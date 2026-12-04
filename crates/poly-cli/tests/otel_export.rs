//! End-to-end: an unreachable collector changes neither the exit code nor the findings.
//!
//! The span shape (root parented by `TRACEPARENT`, child spans per engine, outbound `TRACEPARENT`
//! to a tool) is asserted in `src/telemetry/tests.rs` against the in-memory exporter, which shares
//! the sanitizer and re-parenting with the OTLP path. This test runs the real binary and the real
//! OTLP exporter against a closed port, which is the failure mode the issue calls out.
#![cfg(feature = "otel")]

use std::process::{Command, Output};

fn lint(dir: &std::path::Path, endpoint: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_poly"));
    command.current_dir(dir).args([
        "lint",
        "bad.py",
        "--workspace",
        "never",
        "--no-cache",
        "--color",
        "never",
    ]);
    command.env_remove("OTEL_EXPORTER_OTLP_ENDPOINT");
    command.env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT");
    if let Some(endpoint) = endpoint {
        command
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint)
            .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
            .env("OTEL_EXPORTER_OTLP_TIMEOUT", "200");
    }
    command.output().expect("run poly")
}

#[test]
fn an_unreachable_collector_does_not_change_the_verdict_or_the_report() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("bad.py"), "import os\n").expect("fixture");

    // A port nothing listens on: bind to get a free one, then release it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let endpoint = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);

    let without = lint(dir.path(), None);
    let with = lint(dir.path(), Some(&endpoint));

    assert_eq!(
        without.status.code(),
        with.status.code(),
        "the collector changed the exit code\nstderr: {}",
        String::from_utf8_lossy(&with.stderr)
    );
    assert_eq!(
        without.stdout, with.stdout,
        "the collector changed the report on stdout"
    );
    let stderr = String::from_utf8_lossy(&with.stderr);
    assert!(
        stderr.matches("OpenTelemetry export failed").count() == 1,
        "one warning for an unreachable collector:\n{stderr}"
    );
}
