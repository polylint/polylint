//! `tasks/cancel` and `notifications/cancelled` stop the run they name.
//!
//! The host here holds every run until its run control is cancelled, so the test cancels while
//! the run is provably in flight instead of racing a fast fixture. Once released, the real host
//! services run with the cancelled control: a bridge that did not reach them would rewrite the
//! fixture (`fix`) or complete the task.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use poly_config::run_context::check_stopped;
use poly_frontend_api::ServiceCaller;
use poly_frontend_api::wire::service;
use poly_host_services::Services;
use poly_mcp::PolyMcpServer;
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CancelTaskParams, ClientCapabilities, ClientConfig, GetTaskParams,
    GetTaskResult, Implementation, TaskStatus,
};
use serde_json::Value;

/// A host that holds a run until the run's control is cancelled, then dispatches it for real.
struct HeldHost {
    inner: Arc<Services>,
    started: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl HeldHost {
    fn new() -> (Self, Arc<AtomicBool>, Arc<AtomicBool>) {
        let started = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        (
            Self {
                inner: Arc::new(Services::new()),
                started: Arc::clone(&started),
                stopped: Arc::clone(&stopped),
            },
            started,
            stopped,
        )
    }
}

impl ServiceCaller for HeldHost {
    fn call(&self, service_name: &str, request: &[u8]) -> Result<Vec<u8>, String> {
        if is_run(service_name) {
            self.started.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if check_stopped().is_err() {
                    self.stopped.store(true, Ordering::SeqCst);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "the server never cancelled the run, so the request outlived its cancellation"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        self.inner.call(service_name, request)
    }
}

/// Whether `service_name` starts a run (as opposed to a probe or a maintenance call).
fn is_run(service_name: &str) -> bool {
    matches!(service_name, service::LINT | service::FORMAT | service::WORKSPACE_LINT)
}

type Client = rmcp::service::RunningService<rmcp::RoleClient, ClientConfig>;

async fn connect(host: HeldHost, tasks: bool) -> (Client, tokio::task::JoinHandle<()>) {
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let server = PolyMcpServer::new(Arc::new(host), None);
    let server_task = tokio::spawn(async move {
        let service = server.serve((server_read, server_write)).await.unwrap();
        let _ = service.waiting().await;
    });
    let capabilities = if tasks {
        ClientCapabilities::builder().enable_tasks().build()
    } else {
        ClientCapabilities::default()
    };
    let client = ClientConfig::new(capabilities, Implementation::new("poly-mcp-test", "0.0.0"))
        .serve((client_read, client_write))
        .await
        .unwrap();
    (client, server_task)
}

fn arguments(pairs: &[(&str, Value)]) -> serde_json::Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

/// A repo holding one file, with a config of its own so the run does not read the process
/// working directory's `poly.toml`.
fn fixture(body: &str) -> (tempfile::TempDir, Value) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("poly.toml");
    std::fs::write(&config, "[discovery]\nexclude = []\n").unwrap();
    std::fs::write(dir.path().join("bad.py"), body).unwrap();
    let paths = Value::from(vec![dir.path().display().to_string()]);
    (dir, paths)
}

fn run_arguments(paths: Value, config: &tempfile::TempDir) -> serde_json::Map<String, Value> {
    arguments(&[
        ("scope", Value::from("all")),
        ("paths", paths),
        (
            "config",
            Value::from(config.path().join("poly.toml").display().to_string()),
        ),
    ])
}

fn file_arguments(paths: Value, config: &tempfile::TempDir) -> serde_json::Map<String, Value> {
    arguments(&[
        ("paths", paths),
        (
            "config",
            Value::from(config.path().join("poly.toml").display().to_string()),
        ),
    ])
}

async fn wait_for(flag: &AtomicBool, what: &str) {
    for _ in 0..2_000 {
        if flag.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what} was not reached");
}

async fn wait_settled(client: &Client, task_id: &str) -> GetTaskResult {
    for _ in 0..400 {
        let detailed = client.get_task(GetTaskParams::new(task_id)).await.unwrap();
        if detailed.task.status().is_terminal() {
            return detailed;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("task {task_id} did not settle");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_task_settles_as_cancelled() {
    let (dir, paths) = fixture("import os\n");
    let (host, started, stopped) = HeldHost::new();
    let (client, server_task) = connect(host, true).await;

    let response = client
        .call_tool_once(CallToolRequestParams::new("check").with_arguments(run_arguments(paths, &dir)))
        .await
        .unwrap();
    let create = match response {
        CallToolResponse::Task(create) => create,
        other => panic!("expected a task handle, got {other:?}"),
    };
    let task_id = create.task.task_id.clone();

    wait_for(&started, "the run to start").await;
    client
        .cancel_task(CancelTaskParams::new(task_id.clone()))
        .await
        .unwrap();

    let settled = wait_settled(&client, &task_id).await;
    assert_eq!(
        settled.task.status(),
        TaskStatus::Cancelled,
        "a cancelled task must not finish as completed"
    );
    assert!(
        stopped.load(Ordering::SeqCst),
        "the host saw the run's stop, so the cancellation reached the run"
    );

    client.cancel().await.unwrap();
    let _ = server_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_fix_task_writes_nothing() {
    let (dir, paths) = fixture("import os\n");
    let (host, started, stopped) = HeldHost::new();
    let (client, server_task) = connect(host, true).await;

    let response = client
        .call_tool_once(CallToolRequestParams::new("fix").with_arguments(run_arguments(paths, &dir)))
        .await
        .unwrap();
    let create = match response {
        CallToolResponse::Task(create) => create,
        other => panic!("expected a task handle, got {other:?}"),
    };
    let task_id = create.task.task_id.clone();

    wait_for(&started, "the run to start").await;
    client
        .cancel_task(CancelTaskParams::new(task_id.clone()))
        .await
        .unwrap();
    let settled = wait_settled(&client, &task_id).await;

    assert_eq!(settled.task.status(), TaskStatus::Cancelled);
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("bad.py")).unwrap(),
        "import os\n",
        "the fix run must not write once it has been told to stop"
    );

    client.cancel().await.unwrap();
    let _ = server_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_plain_call_stops_its_run() {
    let (dir, paths) = fixture("import os\n");
    let (host, started, stopped) = HeldHost::new();
    // Without the tasks capability the files scope blocks and answers this request directly.
    let (client, server_task) = connect(host, false).await;

    {
        let call =
            client.call_tool_once(CallToolRequestParams::new("check").with_arguments(file_arguments(paths, &dir)));
        tokio::pin!(call);
        tokio::select! {
            result = &mut call => panic!("the run returned before it was cancelled: {result:?}"),
            () = wait_for(&started, "the run to start") => {}
        }
        // Leaving the scope drops the in-flight request, which sends `notifications/cancelled`.
    }
    wait_for(&stopped, "the run to stop").await;

    client.cancel().await.unwrap();
    let _ = server_task.await;
}
