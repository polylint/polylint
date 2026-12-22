//! A dropped call cancels the run behind it, and the service stays usable.

mod common;

use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use poly_frontend_api::wire::{RunCall, RunReply, RunRequest};
use polylint_sdk::{Linter, Stopped, ToolExecutor, ToolInvocation, ToolOutput, TrustMode};
use polylint_service::RunService;
use tower::{Service, ServiceBuilder, ServiceExt};

/// A tool executor that never finishes until the run's control is cancelled, and reports what it
/// saw.
#[derive(Debug)]
struct BlockingExecutor {
    started: Mutex<Sender<()>>,
    observed: Mutex<Sender<Stopped>>,
}

impl ToolExecutor for BlockingExecutor {
    fn run(&self, _call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        if let Ok(started) = self.started.lock() {
            let _ = started.send(());
        }
        let control = poly_config::RunContext::current()
            .expect("a run pins its context")
            .control()
            .clone();
        let give_up = Instant::now() + Duration::from_secs(10);
        loop {
            match control.check() {
                Err(stopped) => {
                    if let Ok(observed) = self.observed.lock() {
                        let _ = observed.send(stopped);
                    }
                    anyhow::bail!("the run was stopped");
                }
                Ok(()) if Instant::now() >= give_up => anyhow::bail!("the run was never cancelled"),
                Ok(()) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }
}

/// A linter whose every tool call blocks, plus the channels its executor reports on.
fn blocking() -> (Linter, Receiver<()>, Receiver<Stopped>) {
    let (started_tx, started_rx) = channel();
    let (observed_tx, observed_rx) = channel();
    let linter = Linter::builder(TrustMode::Unenforced)
        .offline(true)
        .tool_executor(Arc::new(BlockingExecutor {
            started: Mutex::new(started_tx),
            observed: Mutex::new(observed_tx),
        }))
        .build();
    (linter, started_rx, observed_rx)
}

/// A Go format run: `gofmt` is a host tool, so planning probes it through the executor.
fn format_call(root: &Path, config: &Path) -> RunCall {
    RunCall {
        request: RunRequest {
            paths: vec![common::wire_path(root)],
            config: Some(common::wire_path(config)),
            no_cache: true,
            ..RunRequest::default()
        },
        apply: false,
        workspace: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_timeout_cancels_the_run_and_the_service_stays_usable() {
    let (linter, started, observed) = blocking();
    let project = common::project(&[
        ("go/main.go", "package main\n\nfunc main() {}\n"),
        ("python/app.py", "x = 1\n"),
    ]);
    let (_config_dir, config) = common::config();

    let mut service = ServiceBuilder::new()
        .timeout(Duration::from_secs(5))
        .concurrency_limit(2)
        .service(RunService::format(linter).with_root(project.path()));

    let call = service
        .ready()
        .await
        .expect("a ready service")
        .call(format_call(&project.path().join("go"), &config));
    // Wait for the run to reach its executor before reading the cancellation: a loaded CI runner
    // can take longer to plan than the deadline allows, and a call stopped before the executor ran
    // would never report what it saw. The executor blocks until the deadline, so waiting first
    // cannot let the call finish on its own.
    let (error, reached) = tokio::join!(call, async {
        tokio::task::spawn_blocking(move || started.recv_timeout(Duration::from_secs(30)))
            .await
            .expect("the start signal task")
    });
    reached.expect("the run reaches its executor before the deadline");
    let error = error.expect_err("the timeout layer elapses");
    assert!(
        error.is::<tower::timeout::error::Elapsed>(),
        "a timed-out call fails with the timeout layer's own error: {error}"
    );

    let stopped = observed
        .recv_timeout(Duration::from_secs(10))
        .expect("the run's executor observes the cancellation");
    assert_eq!(stopped, Stopped::Cancelled);

    // The same service, after the abandoned call, still serves a run.
    let reply: RunReply = service
        .ready()
        .await
        .expect("the service is ready again")
        .call(format_call(&project.path().join("python"), &config))
        .await
        .expect("a run after the cancelled one");
    assert_eq!(reply.document["summary"]["checked"], 1, "{}", reply.document);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_the_future_without_polling_cancels_the_started_run() {
    let (linter, started, observed) = blocking();
    let project = common::project(&[
        ("go/main.go", "package main\n\nfunc main() {}\n"),
        ("python/app.py", "x = 1\n"),
    ]);
    let (_config_dir, config) = common::config();
    let mut service = RunService::format(linter).with_root(project.path());

    let future = service.call(format_call(&project.path().join("go"), &config));
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("the run reaches the executor before the future is polled");

    drop(future);

    let stopped = observed
        .recv_timeout(Duration::from_secs(10))
        .expect("the dropped future cancels the run");
    assert_eq!(stopped, Stopped::Cancelled);
}
