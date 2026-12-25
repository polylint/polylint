//! Process isolation for engine components (ADR 0111).
//!
//! The scripted sidecar in `tests/sidecar/fake.py` stands in for a component with an executable
//! form. It crashes on a marker in a file body, hangs, or records that its session was not
//! replayed, so these tests exercise the host's crash, respawn and cancellation paths without a
//! real Rust engine that ships an executable.
#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alef_component_runtime::ComponentManifest;
use common::{config, desc, describe_of, source};
use poly_component_host::{ComponentEngine, ComponentHost, HostOptions, UnavailableKind};
use poly_component_protocol::{
    Describe, PROTOCOL_VERSION, Payload, Response, WireFormatOutput, encode_describe, encode_response,
};
use poly_config::RunContext;
use poly_config::run_context::Entered;
use poly_config::run_control::{RunControl, Stopped};
use poly_config::trust::TrustMode;
use poly_config::v2::Isolation;
use poly_engine_api::engine::{Engine, FormatOutput, SourceFile};
use poly_engine_api::language::Language;
use serde_json::json;
use sha2::{Digest, Sha256};

const COMPONENT: &str = "sh";
const OTHER: &str = "other";
const TARGET: &str = "test-target";
const FAKE: &str = include_str!("sidecar/fake.py");

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// One component's archive, its manifest and the digests the lock records for it.
struct Packaged {
    identity: serde_json::Value,
    provides: serde_json::Value,
    url: String,
    sha256: String,
    size: usize,
    manifest_sha256: String,
}

fn package_component(component: &str, executable: &[u8], dir: &Path) -> Packaged {
    let provides = json!([{
        "contract": "poly", "interface_version": 1, "contract_hash": "11".repeat(32), "implementation": "NewShComponent"
    }]);
    let identity = json!({
        "crate_name": "poly", "component": component, "version": "1.2.3", "target": TARGET,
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
    let path = dir.join(format!("{component}.tar.gz"));
    std::fs::write(&path, &archive).unwrap();
    Packaged {
        identity,
        provides,
        url: format!("file://{}", path.display()),
        sha256: digest(&archive),
        size: archive.len(),
        manifest_sha256: digest(&manifest_bytes),
    }
}

fn lock_with(components: &[Packaged]) -> String {
    let artifacts: Vec<serde_json::Value> = components
        .iter()
        .map(|component| {
            json!({
                "identity": component.identity, "provides": component.provides, "mode": "download",
                "url": component.url, "sha256": component.sha256, "size": component.size,
                "manifest_sha256": component.manifest_sha256, "key_id": ""
            })
        })
        .collect();
    json!({
        "schema_version": 2, "public_keys": {},
        "artifacts": artifacts
    })
    .to_string()
}

fn package(executable: &[u8], dir: &Path) -> String {
    lock_with(&[package_component(COMPONENT, executable, dir)])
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

fn scripted(scenario: &str, isolation: Isolation, sidecars: Vec<String>, restarts: u32, timeout: Duration) -> Fixture {
    let expected = describe_of(shell_desc());
    let dir = tempfile::tempdir().unwrap();
    let lock = package(&fake(scenario, PROTOCOL_VERSION, &expected), dir.path());
    let mut options = HostOptions::new(lock, dir.path().join("cache"));
    options.target = Some(TARGET.to_owned());
    options.sidecars = sidecars;
    options.sidecar_timeout = Some(timeout);
    options.isolation.mode = isolation;
    options.isolation.sidecar_restarts = restarts;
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
    )
}

/// Pin a run context carrying `control` on the calling thread, for the life of the returned
/// [`Entered`]. A stop is read from the pinned context, never from the host.
fn pin(control: RunControl) -> (Arc<RunContext>, Entered) {
    let context = Arc::new(RunContext::builder(TrustMode::Unenforced).control(control).build());
    let entered = Arc::clone(&context).enter();
    (context, entered)
}

/// A host over two sidecar components of one lock, so a second connection can be established after
/// the first has recorded its session.
fn two_components(restarts: u32) -> (tempfile::TempDir, ComponentHost) {
    let expected = describe_of(shell_desc());
    let dir = tempfile::tempdir().unwrap();
    let script = fake("ok", PROTOCOL_VERSION, &expected);
    let lock = lock_with(&[
        package_component(COMPONENT, &script, dir.path()),
        package_component(OTHER, &script, dir.path()),
    ]);
    let mut options = HostOptions::new(lock, dir.path().join("cache"));
    options.target = Some(TARGET.to_owned());
    options.sidecars = vec![COMPONENT.to_owned(), OTHER.to_owned()];
    options.sidecar_timeout = Some(Duration::from_secs(10));
    options.isolation.mode = Isolation::Process;
    options.isolation.sidecar_restarts = restarts;
    let host = ComponentHost::new(options).unwrap();
    (dir, host)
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
fn a_child_that_dies_during_the_replay_is_replayed_again() {
    // The child that replaces the crashed one exits instead of answering a call sent before
    // `Init`, so the replay's own request is the one that finds it dead and triggers the second
    // respawn. The replay must notice the child changed under it and end up on the one that
    // answered its `Init`, not on a generation it sampled before the exchanges.
    let fixture = scripted(
        "exit_before_init",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        2,
        Duration::from_secs(10),
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the first call crashes"
    );
    for call in 1..=3 {
        assert_eq!(
            formatted(&fixture.engine, "echo  hi").unwrap(),
            "FORMATTED",
            "call {call} after the crash must be served"
        );
    }
    assert_eq!(
        fixture.host.manager().unwrap().sidecar_restart_count(COMPONENT),
        Some(2),
        "the crash and the replay's own respawn use the whole budget"
    );
}

#[test]
fn an_interrupted_replay_resumes_on_the_same_child() {
    // The first registration the replayed child receives fails, so the replay stops with `Init`
    // already acknowledged. The next call must finish that replay instead of sending `Init` to a
    // child that has it.
    let fixture = scripted(
        "replay_resumes",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        2,
        Duration::from_secs(10),
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the first call crashes"
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the replayed registration fails"
    );
    for call in 1..=2 {
        assert_eq!(
            formatted(&fixture.engine, "echo  hi").unwrap(),
            "FORMATTED",
            "call {call} after the interrupted replay must finish it and be served"
        );
    }
}

/// Whether a file called `name` exists anywhere under `root`.
fn contains_file(root: &Path, name: &str) -> bool {
    std::fs::read_dir(root).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.file_name().is_some_and(|file| file == name) || (path.is_dir() && contains_file(&path, name))
        })
    })
}

#[test]
fn a_run_stopped_during_a_replayed_init_does_not_send_it_twice() {
    // The replayed child refuses a second `Init`, like the producer does, so the stopped run must
    // record that the first one was accepted.
    let fixture = scripted(
        "slow_replayed_init",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        2,
        Duration::from_secs(10),
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the first call crashes"
    );
    let engine = fixture.engine.clone();
    let control = RunControl::default();
    let cancel = control.clone();
    let run = std::thread::spawn(move || {
        let (_context, _pinned) = pin(control);
        formatted(&engine, "echo  hi")
    });
    let limit = Instant::now() + Duration::from_secs(8);
    while !contains_file(fixture._dir.path(), "replaying-init") {
        assert!(Instant::now() < limit, "the replay never sent Init");
        std::thread::sleep(Duration::from_millis(10));
    }
    cancel.cancel();
    let error = run.join().unwrap().unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");

    assert_eq!(
        formatted(&fixture.engine, "echo  hi").unwrap(),
        "FORMATTED",
        "the next run must resume the replay instead of sending Init again"
    );
}

#[test]
fn a_waiter_for_the_session_lock_answers_its_own_control() {
    // One run's replay hangs in the child's registration and holds the session lock. A run that
    // stops while waiting for it must return its own `Stopped`, not the hung child's timeout.
    let fixture = scripted(
        "hang_on_config",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        2,
        Duration::from_secs(4),
    );
    assert!(
        formatted(&fixture.engine, "echo  hi").is_err(),
        "the first call crashes"
    );
    let slow = fixture.engine.clone();
    let slow_run = std::thread::spawn(move || {
        let (_context, _pinned) = pin(RunControl::default());
        formatted(&slow, "echo  hi")
    });
    std::thread::sleep(Duration::from_millis(200));

    let waiting = fixture.engine.clone();
    let control = RunControl::default();
    let cancel = control.clone();
    let start = Instant::now();
    let waiter = std::thread::spawn(move || {
        let (_context, _pinned) = pin(control);
        formatted(&waiting, "echo  hi")
    });
    std::thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    let error = waiter.join().unwrap().unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "the waiter blocked on the replay instead of answering its control: {:?}",
        start.elapsed()
    );
    // The hung call is left to the sidecar timeout; let the slow run finish so it leaves no child.
    assert!(slow_run.join().unwrap().is_err());
}

#[test]
fn a_run_stopped_during_a_load_does_not_poison_the_host() {
    // `Init` is dispatched even when the run stops while it is in flight, so a stop cannot leave an
    // initialised child behind a slot that recorded a failure.
    let fixture = scripted(
        "slow_init",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(10),
    );
    let engine = fixture.engine.clone();
    let control = RunControl::default();
    let cancel = control.clone();
    let run = std::thread::spawn(move || {
        let (_context, _pinned) = pin(control);
        formatted(&engine, "echo  hi")
    });
    std::thread::sleep(Duration::from_millis(100));
    cancel.cancel();
    let error = run.join().unwrap().unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");

    let (_fresh, _entered) = pin(RunControl::default());
    assert_eq!(
        formatted(&fixture.engine, "echo  hi").unwrap(),
        "FORMATTED",
        "a later run on the same host must load the component instead of reading the stop as its failure"
    );
}

#[test]
fn a_second_component_on_one_host_gets_its_own_session() {
    // Regression: a single host-wide replay was installed on every manager, so a component
    // ensured after another had recorded `Init` was sent the foreign `Init` first — alef replays
    // the setup on the first spawn of every stdio component — and then refused its own.
    let (_dir, host) = two_components(1);
    let first = host.ensure(COMPONENT, true);
    assert!(first.is_usable(), "{first:?}");
    let expected = describe_of(shell_desc());
    let first_engine = host.engine(COMPONENT, &shell_desc(), Some(expected.clone())).unwrap();
    assert_eq!(formatted(&first_engine, "echo  hi").unwrap(), "FORMATTED");

    let second = host.ensure(OTHER, true);
    assert!(second.is_usable(), "{second:?}");
    let second_engine = host.engine(OTHER, &shell_desc(), Some(expected)).unwrap();
    assert_eq!(
        formatted(&second_engine, "echo  hi").unwrap(),
        "FORMATTED",
        "the second component must be initialised with its own session"
    );
    // Both connections stay independent.
    assert_eq!(formatted(&first_engine, "echo  hi").unwrap(), "FORMATTED");
    assert_eq!(formatted(&second_engine, "echo  hi").unwrap(), "FORMATTED");
}

#[test]
fn past_the_restart_budget_the_child_stays_stopped() {
    let fixture = scripted(
        "crash_on_call",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        1,
        Duration::from_secs(10),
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
    let (context, _pinned) = pin(RunControl::default().with_deadline(Instant::now() + Duration::from_secs(5)));
    assert!(context.control().deadline().is_some());
    let fixture = scripted(
        "hang_on_call",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(30),
    );
    let start = Instant::now();
    let error = formatted(&fixture.engine, "echo  hi").unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "the deadline did not stop the call: {:?}",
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
        "hang_on_call",
        Isolation::Process,
        vec![COMPONENT.to_owned()],
        0,
        Duration::from_secs(2),
    );
    let engine = fixture.engine.clone();
    let start = Instant::now();
    let run = control.clone();
    let call = std::thread::spawn(move || {
        let (_context, _pinned) = pin(run);
        formatted(&engine, "echo  hi")
    });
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
    let cancelled = pin(control.clone());
    let again = formatted(&fixture.engine, "echo  hi").unwrap_err();
    drop(cancelled);
    assert!(format!("{again:#}").contains("cancelled"), "{again:#}");
    // The abandoned call is reaped by the sidecar timeout; let it happen so the test leaves no
    // child behind (the host outlives the run, as a long-lived host does).
    std::thread::sleep(Duration::from_millis(2500));
}

#[test]
fn a_cancelled_run_does_not_stop_a_later_run_on_the_same_host() {
    // Regression: the run's control used to live on the host for its whole life, so a cancelled
    // run failed every later run on the same host (ADR 0106: a passed host serves many runs).
    let fixture = process();
    let control = RunControl::default();
    let (_context, _pinned) = pin(control.clone());
    control.cancel();
    let error = formatted(&fixture.engine, "echo  hi").unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
    drop(_pinned);

    let (_fresh, _entered) = pin(RunControl::default());
    assert_eq!(
        formatted(&fixture.engine, "echo  hi").unwrap(),
        "FORMATTED",
        "a later run on the same host must not inherit the earlier run's cancellation"
    );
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
