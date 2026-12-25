//! The run boundary: a component loaded by an earlier run of the same process is told when a new
//! one starts, before the new run's first request, so it forgets what it memoised from project
//! files. `poly mcp` on a core build is that process.
//!
//! The run counter is process-wide, so these tests live in a binary of their own and take a lock.

mod common;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{FakeComponent, config, desc, describe_of, init, source};
use poly_component_host::{ComponentEngine, ComponentSlot, ComponentTransport};
use poly_component_protocol::{decode_request, hooks};
use poly_config::RunContext;
use poly_config::run_control::{RunControl, Stopped};
use poly_config::trust::TrustMode;
use poly_engine_api::engine::Engine;
use poly_engine_api::host_hooks::begin_run;

static RUNS: Mutex<()> = Mutex::new(());

fn engine_with(hooks: u32) -> (ComponentEngine, Arc<FakeComponent>) {
    let wire = desc(hooks, "none");
    let fake = FakeComponent::new(describe_of(wire.clone()));
    let slot = ComponentSlot::from_transport("demo-component", Some(describe_of(wire.clone())), init(), fake.clone());
    let engine = ComponentEngine::new("demo-component", &wire, "0123456789abcdef0123456789abcdef", slot).unwrap();
    (engine, fake)
}

#[test]
fn a_component_loaded_in_this_run_is_not_told_about_it() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    begin_run();
    let (engine, fake) = engine_with(0);
    engine.lint(&source("a"), &config(4)).unwrap();
    engine.format(&source("a"), &config(4)).unwrap();
    assert_eq!(fake.count("RunBoundary"), 0, "{:?}", fake.calls());
}

#[test]
fn a_new_run_is_announced_once_before_its_first_lint() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let (engine, fake) = engine_with(0);
    engine.lint(&source("a"), &config(4)).unwrap();
    begin_run();
    engine.lint(&source("a"), &config(4)).unwrap();
    engine.lint(&source("b"), &config(4)).unwrap();
    assert_eq!(
        fake.calls(),
        ["Init", "RegisterConfig", "Lint", "RunBoundary", "Lint", "Lint"]
    );
}

#[test]
fn a_new_run_is_announced_before_a_format_and_before_a_configless_request() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let (engine, fake) = engine_with(hooks::LINT_CACHE_SALT);
    engine.format(&source("a"), &config(4)).unwrap();
    begin_run();
    engine.format(&source("a"), &config(4)).unwrap();
    begin_run();
    let _ = engine.lint_cache_salt(&source("a"));
    let calls = fake.calls();
    assert_eq!(calls[2..5], ["Format", "RunBoundary", "Format"], "{calls:?}");
    assert_eq!(calls[5], "RunBoundary", "{calls:?}");
    assert_eq!(calls.len(), 7, "{calls:?}");
}

#[test]
fn concurrent_first_requests_of_a_run_announce_it_once_and_never_overtake_it() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let (engine, fake) = engine_with(0);
    engine.lint(&source("a"), &config(4)).unwrap();
    begin_run();
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                engine.lint(&source("a"), &config(4)).unwrap();
            });
        }
    });
    let calls = fake.calls();
    assert_eq!(fake.count("RunBoundary"), 1, "{calls:?}");
    assert_eq!(
        calls[3], "RunBoundary",
        "no request of the new run precedes it: {calls:?}"
    );
}

/// A component whose first `held` request does not return until the test releases it.
struct Gated {
    inner: Arc<FakeComponent>,
    held: &'static str,
    entered: Sender<()>,
    release: Mutex<Option<Receiver<()>>>,
}

impl ComponentTransport for Gated {
    fn describe(&self) -> anyhow::Result<Vec<u8>> {
        self.inner.describe()
    }

    fn call(&self, header: &[u8], body: &[u8]) -> anyhow::Result<Vec<u8>> {
        if decode_request(header)?.variant_name() == self.held {
            let gate = self.release.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(gate) = gate {
                self.entered.send(())?;
                gate.recv()?;
            }
        }
        self.inner.call(header, body)
    }
}

/// While one run's `held` request hangs, cancel a second run waiting behind it: it must answer its
/// own control. `prepare` runs before the two runs start.
fn cancelled_waiter_behind(held: &'static str, prepare: impl FnOnce(&ComponentEngine)) {
    let wire = desc(0, "none");
    let (entered, entered_rx) = channel();
    let (release, release_rx) = channel();
    let gated = Arc::new(Gated {
        inner: FakeComponent::new(describe_of(wire.clone())),
        held,
        entered,
        release: Mutex::new(Some(release_rx)),
    });
    let slot = ComponentSlot::from_transport("demo-component", Some(describe_of(wire.clone())), init(), gated);
    let engine = ComponentEngine::new("demo-component", &wire, "0123456789abcdef0123456789abcdef", slot).unwrap();
    prepare(&engine);

    let holder = engine.clone();
    let holding = std::thread::spawn(move || holder.lint(&source("a"), &config(4)));
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let control = RunControl::default();
    let cancel = control.clone();
    let (answer, answered) = channel();
    let waiting = std::thread::spawn(move || {
        let context = Arc::new(RunContext::builder(TrustMode::Unenforced).control(control).build());
        let _pinned = context.enter();
        let _ = answer.send(waiting_lint(&engine));
    });
    std::thread::sleep(Duration::from_millis(200));
    cancel.cancel();
    let outcome = answered.recv_timeout(Duration::from_secs(5));
    // Released before asserting, so a blocked waiter fails the test instead of hanging it.
    release.send(()).unwrap();
    holding.join().unwrap().unwrap();
    waiting.join().unwrap();

    let error = outcome
        .expect("the cancelled run stayed blocked behind the hung request")
        .unwrap_err();
    assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{error:#}");
}

fn waiting_lint(engine: &ComponentEngine) -> anyhow::Result<()> {
    engine.lint(&source("a"), &config(4)).map(drop)
}

#[test]
fn a_cancelled_run_does_not_wait_for_another_runs_hung_announcement() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    cancelled_waiter_behind("RunBoundary", |engine| {
        engine.lint(&source("a"), &config(4)).unwrap();
        begin_run();
    });
}

#[test]
fn a_cancelled_run_does_not_wait_for_another_runs_hung_registration() {
    let _serial = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    cancelled_waiter_behind("RegisterConfig", |_| {});
}
