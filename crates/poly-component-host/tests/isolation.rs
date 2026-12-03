//! Process isolation for engine components (ADR 0111).
//!
//! The scripted sidecar in `tests/sidecar/fake.py` stands in for a component with an executable
//! form. It crashes on a marker in a file body, hangs, or records that its session was not
//! replayed, so these tests exercise the host's crash, respawn and cancellation paths without a
//! real Rust engine that ships an executable.
#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alef_component_runtime::ComponentManifest;
use common::{config, desc, describe_of, source};
use poly_component_host::{ComponentEngine, ComponentHost, HostOptions, UnavailableKind};
use poly_component_protocol::{
    Describe, PROTOCOL_VERSION, Payload, Response, WireFormatOutput, encode_describe, encode_response,
};
use poly_config::run_control::{RunControl, Stopped};
use poly_config::v2::Isolation;
use poly_engine_api::engine::{Engine, FormatOutput, SourceFile};
use poly_engine_api::language::Language;
use serde_json::json;
use sha2::{Digest, Sha256};

const COMPONENT: &str = "sh";
const TARGET: &str = "test-target";
const FAKE: &str = include_str!("sidecar/fake.py");

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn package(executable: &[u8], dir: &Path) -> String {
    let provides = json!([{
        "contract": "poly", "interface_version": 1, "contract_hash": "11".repeat(32), "implementation": "NewShComponent"
    }]);
    let identity = json!({
        "crate_name": "poly", "component": COMPONENT, "version": "1.2.3", "target": TARGET,
        "feature_hash": "33".repeat(32), "contract_hash": "11".repeat(32)
    });
    let manifest: ComponentManifest = serde_json::from_value(json!({
        "schema_version": 2, "abi_version": 1, "identity": identity, "provides": provides,
        "features": [], "default_features": false,
        "library": {"file": "sidecar", "sha256": digest(executable), "size": executable.len()}
    }))
    .unwrap();
    let manifest_bytes = manifest.canonical_bytes().unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in [("component.json", &manifest_bytes[..]), ("sidecar", executable)] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o700);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes).unwrap();
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &builder.into_inner().unwrap()).unwrap();
    let archive = gz.finish().unwrap();
    let path = dir.join("component.tar.gz");
    std::fs::write(&path, &archive).unwrap();
    json!({
        "schema_version": 2, "public_keys": {},
        "artifacts": [{
            "identity": identity, "provides": provides, "mode": "download",
            "url": format!("file://{}", path.display()), "sha256": digest(&archive), "size": archive.len(),
            "manifest_sha256": digest(&manifest_bytes), "key_id": ""
        }]
    })
    .to_string()
}

fn shell_desc() -> poly_component_protocol::WireEngineDesc {
    let mut wire = desc(0, "none");
    wire.name = "shfmt".into();
    wire.languages = vec!["shell".into()];
    wire.capabilities.lint = false;
    wire
}

fn shell(text: &str) -> SourceFile {
    SourceFile {
        language: Language::Shell,
        path: PathBuf::from("run.sh"),
        ..source(text)
    }
}

fn response(payload: Payload) -> Vec<u8> {
    encode_response(&Response {
        result: Ok(payload),
        logs: Vec::new(),
    })
    .unwrap()
}

fn fake(scenario: &str, init_protocol: u32, describe: &Describe) -> Vec<u8> {
    FAKE.replace("__SCENARIO__", scenario)
        .replace(
            "__INIT__",
            &hex::encode(response(Payload::Init {
                protocol: init_protocol,
                component_version: "1.2.3".into(),
            })),
        )
        .replace("__OK__", &hex::encode(response(Payload::Ok)))
        .replace("__DESCRIBE__", &hex::encode(encode_describe(describe).unwrap()))
        .replace(
            "__FORMATTED__",
            &hex::encode(response(Payload::Formatted(WireFormatOutput::Formatted(
                "FORMATTED".into(),
            )))),
        )
        .replace(
            "__FORMATTED_CRLF__",
            &hex::encode(response(Payload::Formatted(WireFormatOutput::Formatted(
                "a\r\nb\r\n".into(),
            )))),
        )
        .into_bytes()
}

struct Fixture {
    _dir: tempfile::TempDir,
    host: ComponentHost,
    engine: ComponentEngine,
}

#[allow(clippy::too_many_arguments)]
fn scripted(
    scenario: &str,
    isolation: Isolation,
    sidecars: Vec<String>,
    restarts: u32,
    timeout: Duration,
    control: Option<RunControl>,
) -> Fixture {
    let expected = describe_of(shell_desc());
    let dir = tempfile::tempdir().unwrap();
    let lock = package(&fake(scenario, PROTOCOL_VERSION, &expected), dir.path());
    let mut options = HostOptions::new(lock, dir.path().join("cache"));
    options.target = Some(TARGET.to_owned());
    options.sidecars = sidecars;
    options.sidecar_timeout = Some(timeout);
    options.isolation.mode = isolation;
    options.isolation.sidecar_restarts = restarts;
    options.control = control;
    let host = ComponentHost::new(options).unwrap();
    let available = host.ensure(COMPONENT, true);
    assert!(available.is_usable(), "{available:?}");
    let engine = host.engine(COMPONENT, &shell_desc(), Some(expected)).unwrap();
    Fixture {
        _dir: dir,
        host,
        engine,
    }
}

fn process() -> Fixture {
    scripted(
        "ok",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(10),
        None,
    )
}

fn formatted(engine: &ComponentEngine, text: &str) -> anyhow::Result<String> {
    match engine.format(&shell(text), &config(2))? {
        FormatOutput::Formatted(text) => Ok(text),
        FormatOutput::Unchanged => Ok(String::new()),
    }
}

#[test]
fn process_and_in_process_modes_return_identical_output() {
    let in_process = scripted(
        "ok",
        Isolation::InProcess,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(10),
        None,
    );
    let process = process();
    for text in ["echo  hi", "if true; then\necho  hi\nfi\n"] {
        assert_eq!(
            formatted(&process.engine, text).unwrap(),
            formatted(&in_process.engine, text).unwrap(),
            "the isolation gate changed the result"
        );
    }
}

#[test]
fn a_component_without_an_executable_form_is_unavailable_not_loaded_in_process() {
    let expected = describe_of(shell_desc());
    let dir = tempfile::tempdir().unwrap();
    let lock = package(&fake("ok", PROTOCOL_VERSION, &expected), dir.path());
    let mut options = HostOptions::new(lock, dir.path().join("cache"));
    options.target = Some(TARGET.to_owned());
    options.sidecars = Vec::new();
    options.isolation.mode = Isolation::Process;
    let host = ComponentHost::new(options).unwrap();
    let unavailable = host.ensure(COMPONENT, true);
    let poly_component_host::Availability::Unavailable(reason) = unavailable else {
        panic!("a dylib-only component must not be usable under process isolation: {unavailable:?}");
    };
    assert_eq!(reason.kind, UnavailableKind::NoExecutableForm);
    assert!(reason.detail.contains("no executable form"), "{reason:?}");
    assert!(host.engine(COMPONENT, &shell_desc(), Some(expected)).is_err());
}

#[test]
fn an_abort_fails_only_the_file_in_flight_and_the_host_survives() {
    let fixture = scripted(
        "abort_on_body",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        1,
        Duration::from_secs(10),
        None,
    );
    let error = formatted(&fixture.engine, "ABORT").unwrap_err();
    assert!(format!("{error:#}").contains("Format failed"), "{error:#}");
    // The crash was a call failure, not a host crash: the next file respawns and is served.
    assert_eq!(formatted(&fixture.engine, "echo  hi").unwrap(), "FORMATTED");
}

#[test]
fn a_concurrent_run_on_another_host_completes_while_one_child_aborts() {
    let crashing = scripted(
        "abort_on_body",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        1,
        Duration::from_secs(10),
        None,
    );
    let other = process();
    let crash_engine = crashing.engine.clone();
    let other_engine = other.engine.clone();
    let crash = std::thread::spawn(move || formatted(&crash_engine, "ABORT"));
    let concurrent = std::thread::spawn(move || formatted(&other_engine, "echo  hi"));
    assert!(crash.join().unwrap().is_err());
    assert_eq!(concurrent.join().unwrap().unwrap(), "FORMATTED");
    assert_eq!(formatted(&crashing.engine, "echo  hi").unwrap(), "FORMATTED");
}

#[test]
fn a_crash_once_is_respawned_with_its_session_replayed() {
    let fixture = scripted(
        "crash_once_require_session",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        1,
        Duration::from_secs(10),
        None,
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the first call crashes"
    );
    assert_eq!(
        formatted(&fixture.engine, "echo  hi").unwrap(),
        "FORMATTED",
        "the respawned child must have received Init and RegisterConfig before the call"
    );
    assert_eq!(
        fixture.host.manager().unwrap().sidecar_restart_count(COMPONENT),
        Some(1)
    );
}

#[test]
fn past_the_restart_budget_the_child_stays_stopped() {
    let fixture = scripted(
        "crash_at_3",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        1,
        Duration::from_secs(10),
        None,
    );
    assert!(formatted(&fixture.engine, "echo  hi").is_err());
    // The one allowed respawn starts a fresh child that crashes again.
    assert!(formatted(&fixture.engine, "echo  hi").is_err());
    // The budget is spent: no second respawn, and later calls report the stopped connection.
    let error = formatted(&fixture.engine, "echo  hi").unwrap_err();
    assert!(format!("{error:#}").to_lowercase().contains("stopped"), "{error:#}");
}

#[test]
fn a_hung_child_is_killed_at_the_runs_deadline() {
    // Far enough out that a loaded machine still finishes installing the test component, short
    // enough that the 30-second sidecar timeout cannot be what ends the call.
    let control = RunControl::default().with_deadline(Instant::now() + Duration::from_secs(5));
    let fixture = scripted(
        "hang_at_3",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(30),
        Some(control),
    );
    let start = Instant::now();
    let error = formatted(&fixture.engine, "echo  hi").unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "the deadline did not kill the child: {:?}",
        start.elapsed()
    );
    let text = format!("{error:#}");
    assert!(
        text.contains("deadline") || text.to_lowercase().contains("timed out") || text.contains("timeout"),
        "{text}"
    );
}

#[test]
fn cancelling_the_run_abandons_the_hung_call() {
    let control = RunControl::default();
    let fixture = scripted(
        "hang_at_3",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(2),
        Some(control.clone()),
    );
    let engine = fixture.engine.clone();
    let start = Instant::now();
    let call = std::thread::spawn(move || formatted(&engine, "echo  hi"));
    std::thread::sleep(Duration::from_millis(200));
    control.cancel();
    let error = call.join().unwrap().unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "cancellation waited for the sidecar timeout: {:?}",
        start.elapsed()
    );
    // A stopped run dispatches no further call.
    let again = formatted(&fixture.engine, "echo  hi").unwrap_err();
    assert!(format!("{again:#}").contains("cancelled"), "{again:#}");
    // The abandoned call is reaped by the sidecar timeout; let it happen so the test leaves no
    // child behind (the host outlives the run, as a long-lived host does).
    std::thread::sleep(Duration::from_millis(2500));
}

#[test]
fn an_isolation_override_beats_the_default() {
    let expected = describe_of(shell_desc());
    let dir = tempfile::tempdir().unwrap();
    let lock = package(&fake("ok", PROTOCOL_VERSION, &expected), dir.path());
    let mut options = HostOptions::new(lock, dir.path().join("cache"));
    options.target = Some(TARGET.to_owned());
    options.sidecars = vec![COMPONENT.to_owned()];
    options.isolation.mode = Isolation::Process;
    options
        .isolation
        .overrides
        .insert(COMPONENT.to_owned(), Isolation::InProcess);
    let host = ComponentHost::new(options).unwrap();
    assert!(host.ensure(COMPONENT, true).is_usable());
}
