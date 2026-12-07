//! Retrying and resetting a failed component load.
//!
//! A slot remembers a failure for the life of its host unless it is reset, and a load is attempted
//! once by default. These tests cover the reset and the opt-in retry policy (issue #253).

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use alef_component_runtime::ComponentManager;
use common::{FakeComponent, config, desc, describe_of, source};
use poly_component_host::{
    ComponentHost, ComponentSlot, ComponentTransport, HostOptions, InitParams, RetryPolicy, SlotStatus,
    TransportConnector,
};
use poly_engine_api::engine::Engine;

const TARGET: &str = "test-target";

fn lock() -> String {
    format!(
        r#"{{"schema_version":2,"public_keys":{{}},"artifacts":[{{
            "identity":{{"crate_name":"c","component":"demo-component","version":"1.0.0","target":"{TARGET}",
                         "feature_hash":"{h}","contract_hash":"{h}"}},
            "provides":[],"mode":"download","url":"https://example.invalid/demo.tar.gz",
            "sha256":"{sha}","size":1,"manifest_sha256":"{h}","key_id":"k"}}]}}"#,
        h = "11".repeat(32),
        sha = "ab".repeat(32),
    )
}

/// A connector that fails, panics or succeeds on demand and counts every load attempt.
struct Connector {
    attempts: AtomicUsize,
    /// Every attempt fails while this is set.
    fail: AtomicBool,
    /// Fail only the first attempt, so a retry can succeed.
    fail_first: bool,
    /// Panic on every attempt instead of failing.
    panic: bool,
    fake: Arc<FakeComponent>,
}

impl TransportConnector for Connector {
    fn connect(&self, _: &ComponentManager, id: &str) -> anyhow::Result<Arc<dyn ComponentTransport>> {
        assert_eq!(id, "demo-component");
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if self.panic {
            panic!("connector exploded");
        }
        if self.fail.load(Ordering::SeqCst) || (self.fail_first && attempt == 1) {
            anyhow::bail!("download failed");
        }
        Ok(self.fake.clone())
    }
}

fn host(retries: u32, fail_first: bool, panic: bool) -> (ComponentHost, Arc<Connector>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = HostOptions::new(lock(), PathBuf::from(dir.path()));
    options.target = Some(TARGET.into());
    options.offline = true;
    options.allow_unsigned = true;
    options.retries = retries;
    options.retry_delay = std::time::Duration::ZERO;
    let connector = Arc::new(Connector {
        attempts: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
        fail_first,
        panic,
        fake: FakeComponent::new(describe_of(desc(0, "none"))),
    });
    let host = ComponentHost::new(options).unwrap().with_connector(connector.clone());
    (host, connector, dir)
}

fn engine_of(host: &ComponentHost) -> poly_component_host::ComponentEngine {
    host.engine("demo-component", &desc(0, "none"), None).unwrap()
}

#[test]
fn reset_makes_the_next_call_load_again_and_a_success_is_served() {
    let (host, connector, _dir) = host(0, false, false);
    let engine = engine_of(&host);
    connector.fail.store(true, Ordering::SeqCst);
    let first = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    assert!(first.contains("download failed"), "{first}");
    assert_eq!(connector.attempts.load(Ordering::SeqCst), 1);
    assert!(matches!(engine.slot().status(), SlotStatus::Failed(_)));

    assert!(host.reset("demo-component"));
    assert_eq!(engine.slot().status(), SlotStatus::Unloaded);
    assert!(!host.reset("demo-component"), "an unloaded slot is already reset");
    assert!(!host.reset("missing-component"), "no slot, nothing to reset");

    connector.fail.store(false, Ordering::SeqCst);
    engine
        .lint(&source("x"), &config(4))
        .expect("the reset slot loads again");
    assert_eq!(
        connector.attempts.load(Ordering::SeqCst),
        2,
        "one attempt per connection"
    );
    assert_eq!(engine.slot().status(), SlotStatus::Ready);
    assert!(!host.reset("demo-component"), "a ready slot is left alone");
    assert_eq!(connector.attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn the_default_policy_remembers_the_failure_and_never_retries() {
    let options = HostOptions::new(lock(), PathBuf::from("cache"));
    assert_eq!(options.retries, 0, "the retry policy is off by default");
    assert!(options.retry_delay.is_zero());

    let (host, connector, _dir) = host(0, false, false);
    connector.fail.store(true, Ordering::SeqCst);
    let engine = engine_of(&host);
    let first = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    let second = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    assert_eq!(first, second);
    assert_eq!(
        connector.attempts.load(Ordering::SeqCst),
        1,
        "no retry without a policy"
    );
}

#[test]
fn a_panic_is_retried_only_under_the_policy_and_never_past_the_bound() {
    let (off, off_connector, _d1) = host(0, false, true);
    let engine = engine_of(&off);
    let error = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    assert!(error.contains("panicked"), "{error}");
    assert_eq!(off_connector.attempts.load(Ordering::SeqCst), 1, "off by default");
    let again = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    assert_eq!(again, error, "the panic is remembered");

    let (on, on_connector, _d2) = host(2, false, true);
    let engine = engine_of(&on);
    let error = engine.lint(&source("x"), &config(4)).unwrap_err().to_string();
    assert!(error.contains("panicked"), "{error}");
    assert_eq!(
        on_connector.attempts.load(Ordering::SeqCst),
        3,
        "two retries, three attempts"
    );
    let _ = engine.lint(&source("x"), &config(4)).unwrap_err();
    assert_eq!(
        on_connector.attempts.load(Ordering::SeqCst),
        3,
        "a remembered failure is not retried again"
    );
}

#[test]
fn concurrent_first_calls_load_once() {
    let (host, connector, _dir) = host(0, false, false);
    let engine = engine_of(&host);
    let barrier = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                engine.lint(&source("x"), &config(4)).expect("the component loads");
            });
        }
    });
    assert_eq!(
        connector.attempts.load(Ordering::SeqCst),
        1,
        "one load for every caller"
    );
}

#[test]
fn concurrent_first_calls_serialise_every_retry() {
    let (host, connector, _dir) = host(1, true, false);
    let engine = engine_of(&host);
    let barrier = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                engine
                    .lint(&source("x"), &config(4))
                    .expect("the retry a single caller makes serves every waiter");
            });
        }
    });
    assert_eq!(
        connector.attempts.load(Ordering::SeqCst),
        2,
        "one failed attempt and one retry, not one attempt per caller"
    );
}

/// Reading the slot's status while a load is in flight must not wait for the load: the state
/// lock is only held for the state transition, and the load runs on its cell.
#[test]
fn reading_the_status_during_a_load_does_not_wait_for_it() {
    use std::sync::mpsc;

    let fake = FakeComponent::new(describe_of(desc(0, "none")));
    let (started, loading) = mpsc::channel();
    let (answered, status) = mpsc::channel();
    let status = std::sync::Mutex::new(status);
    let blocked = Arc::new(AtomicBool::new(false));
    let loader_blocked = Arc::clone(&blocked);
    let slot = ComponentSlot::lazy(
        "demo-component",
        None,
        InitParams::default(),
        RetryPolicy::NONE,
        None,
        move || {
            started.send(()).expect("the loader starts");
            // A status read that waited on the load would never answer here, and the timeout
            // keeps this a failed assertion rather than a hung test.
            let answered = status
                .lock()
                .expect("the status channel")
                .recv_timeout(Duration::from_secs(2));
            if answered.is_err() {
                loader_blocked.store(true, Ordering::SeqCst);
            }
            Ok(fake.clone())
        },
    );
    let observer = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || {
            loading.recv_timeout(Duration::from_secs(2)).expect("the load started");
            answered.send(slot.status()).expect("the status answers");
        })
    };
    slot.connection().expect("the load finishes");
    observer.join().expect("the observer");
    assert!(!blocked.load(Ordering::SeqCst), "status() waited for the load");
    assert_eq!(slot.status(), SlotStatus::Ready);
}

#[test]
fn reset_all_returns_every_failed_slot() {
    let (host, connector, _dir) = host(0, false, false);
    let engine = engine_of(&host);
    connector.fail.store(true, Ordering::SeqCst);
    let _ = engine.lint(&source("x"), &config(4)).unwrap_err();
    assert_eq!(host.reset_all(), 1);
    assert_eq!(host.reset_all(), 0, "a second reset finds nothing failed");
}
