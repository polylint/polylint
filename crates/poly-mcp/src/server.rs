//! The MCP server: a [`PolyMcpServer`] exposing poly over stdio as four tools.
//!
//! ## Tools
//!
//! Annotations are per tool, and clients grant permissions per tool name, so the tools are
//! split along the annotation boundary and everything inside one class is a parameter (ADR
//! 0076):
//!
//! - `check` — a lint or format run that writes nothing, the whole-project phase in check mode,
//!   or both. Not read-only: it runs the tools the repository's `poly.toml` configures, so a
//!   client auto-approving read-only tools would otherwise execute a cloned repository's
//!   programs. Open-world: a run may download a missing engine component.
//! - `fix` — the same runs with fixes applied. Destructive.
//! - `info` — version, effective config, config validation, rules, components and cache state.
//!   Read-only and closed-world: it never downloads and never runs repository tools.
//! - `manage` — result-cache and component maintenance. Destructive and open-world.
//!
//! ## Output
//!
//! Every tool returns rmcp **structured content** plus one text block carrying the same value
//! as JSON or compact **TOON** (`format`). `check` and `fix` return the CLI's `--format json`
//! document; a run that could not start, or a requested phase that did not run, returns
//! `{error: {kind, message}, summary: null}` with `isError`. So do arguments a tool cannot act
//! on (`kind: usage`): an unknown key, a wrong value, a parameter that does not apply to the
//! chosen `scope`, `action` or `topics`. Only an unknown tool name is a JSON-RPC error. The
//! schemas are resources (see [`resources`]), not tool `outputSchema`s.
//!
//! ## Identity
//!
//! Every result carries the serving binary's identity (see [`crate::identity`]) under a `poly`
//! key in `structured_content` and in `_meta`. The server fingerprints its own executable at
//! startup and re-checks it per request: if the binary is replaced or deleted underneath a
//! long-lived server, every call but `info {topics: ["version"]}` answers with a `stale` failure
//! rather than with superseded behaviour.
//!
//! ## Tasks
//!
//! `check`/`fix` with `scope: workspace` or `all`, a `files` run that must download a
//! component, and a `components_install` that must download are SEP-2663 **async Tasks** when
//! the client declared the tasks capability (via [`rmcp::task_manager`]); otherwise the call
//! blocks and returns the result.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use poly_config::{RunContext, RunControl};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, GetTaskParams, GetTaskResult,
    Implementation, JsonObject, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, RequestMetaObject, ResultType,
    ServerCapabilities, ServerConfig, Tool, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::task_manager::{TaskExit, TaskManager, TaskOptions};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use poly_frontend_api::ServiceCaller;
use poly_frontend_api::dto::FailureKind;

mod arguments;
mod info;
mod manage;
mod params;
pub mod resources;
mod run;

use crate::backend::Backend;
use crate::dto::{failure_result, usage_result};
use crate::identity::{self, ExecutableWatch};
use params::{CHECK, FIX, INFO, InfoParams, ManageParams, RunParams};

/// What every tool's result means, said once instead of in every description.
const INSTRUCTIONS: &str = "poly lints and formats every language with one config. Tools: `check` (no \
    writes), `fix` (writes), `info` (read-only), `manage` (cache, components). `check`/`fix` run the tools the \
    repository's poly.toml configures: use them only on repositories you trust. Results are the CLI's \
    `--format json` document plus a `poly` identity block. `isError` means the run did not verify what was \
    asked: a file failed, a requested phase did not run, or nothing ran, which is `{error: {kind, message}, \
    summary: null}` (invalid or inapplicable arguments are `kind: usage`). Findings and drift are not errors. \
    Gate on `summary.checked`, not on an empty `results`: a clean file has no record. `degraded` names native \
    tools not on PATH; their files still count as checked. Whole-project scopes and component downloads \
    return a Task if the client supports it; poll tasks/get. Output schemas: poly://schema/ resources.";

/// MCP server exposing poly's checks, fixes, state and maintenance as four tools.
#[derive(Clone)]
pub struct PolyMcpServer {
    /// Store and executor for the async Tasks.
    task_manager: TaskManager,
    /// The host's services, the only way this server reaches an engine.
    backend: Backend,
    /// Config path passed on the command line (`poly mcp --config`); used as the
    /// fallback when a request does not name its own config.
    config_override: Option<PathBuf>,
    /// Fingerprint of the executable this server started from, re-checked on
    /// every request so an upgrade underneath a running server fails loudly
    /// instead of answering with superseded behaviour.
    executable: ExecutableWatch,
    /// The stop handle of every task now running, keyed by task id.
    ///
    /// `tasks/cancel` acknowledges as soon as rmcp records the intent, so the handler cancels
    /// through this map *before* it acknowledges: the run stops being able to write at the
    /// acknowledgement, not when the task body next observes its context. A task registers before
    /// it starts blocking work and checks the context once, which closes the window between
    /// `spawn` and registration.
    cancels: Arc<Mutex<HashMap<String, RunControl>>>,
}

/// Teach the process the host's engine versions and schemas. A failure leaves the defaults (an
/// empty engine digest, no host schema resources) rather than refusing to serve: the tools
/// themselves report the host's error when it matters.
fn install_host_metadata(backend: &Backend) {
    match backend.engines() {
        Ok(engines) => identity::install_host(&engines),
        Err(error) => eprintln!("poly mcp: cannot read the host's engine versions: {error:#}"),
    }
    match backend.schemas() {
        Ok(schemas) => resources::install_host_schemas(schemas),
        Err(error) => eprintln!("poly mcp: cannot read the host's output schemas: {error:#}"),
    }
}

/// Resolve the effective config path for a request: an explicit per-request
/// path wins, otherwise the server-wide override (if any).
fn effective_config(request: Option<String>, server: &Option<PathBuf>) -> Option<String> {
    request.or_else(|| server.as_ref().map(|p| p.display().to_string()))
}

/// Whether the client declared the tasks capability.
fn supports_tasks(context: &RequestContext<RoleServer>) -> bool {
    context.client_capabilities().is_some_and(|caps| caps.supports_tasks())
}

/// The span one tool call runs under: a bare one normally, or one whose `traceparent` field names
/// the caller's W3C parent (SEP-414) when `_meta` carries it.
///
/// The field is the whole seam. A host that installed an OpenTelemetry layer reads it when the
/// span starts and parents the exported span there; with no layer the span stays local `tracing`
/// state, and neither the field nor its value is ever written to a report or logged.
fn call_span(tool: &str, meta: &RequestMetaObject) -> tracing::Span {
    match (meta.get_traceparent(), meta.get_tracestate()) {
        (Some(traceparent), Some(tracestate)) => {
            tracing::info_span!("poly.mcp.tool", tool = tool, traceparent, tracestate)
        }
        (Some(traceparent), None) => tracing::info_span!("poly.mcp.tool", tool = tool, traceparent),
        (None, _) => tracing::info_span!("poly.mcp.tool", tool = tool),
    }
}

/// Run a closure with `span` current.
///
/// `tracing` spans are thread-local, and a blocking task starts on a worker thread with no span
/// entered: a span created there would be exported as a new root instead of a child of the MCP
/// call. Every hand-off to `spawn_blocking` goes through this so the call's span stays the parent.
fn with_span<T>(span: tracing::Span, work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    move || span.in_scope(work)
}

/// Run a synchronous operation on a blocking task. Only a panic is an MCP error here: what the
/// operation reports is the caller's to turn into a result.
async fn run_blocking<F, T>(operation: F) -> Result<T, ErrorData>
where
    F: FnOnce() -> Result<T, ErrorData> + Send + 'static,
    T: Send + 'static,
{
    join_blocking(tokio::task::spawn_blocking(with_span(tracing::Span::current(), operation)).await)
}

/// A blocking join's outcome. Only a panic is an MCP error here: what the operation reports is
/// the caller's to turn into a result.
fn join_blocking<T>(joined: Result<Result<T, ErrorData>, tokio::task::JoinError>) -> Result<T, ErrorData> {
    match joined {
        Ok(result) => result,
        Err(join_error) => Err(ErrorData::internal_error(
            format!("engine task panicked: {join_error}"),
            None,
        )),
    }
}

/// A run context carrying the process snapshot the CLI would run with (trust, offline mode,
/// overrides, worker budget) and the stop handle the caller cancels.
fn run_context() -> (Arc<RunContext>, RunControl) {
    let control = RunControl::default();
    let context = Arc::new(RunContext::from_process().with_control(control.clone()));
    (context, control)
}

/// Run a synchronous operation on a blocking task with a [`RunControl`] the caller can cancel.
///
/// The context is entered on the blocking thread, so the host services (`poly-host-services`)
/// attach it to the run. When `cancelled` resolves the control is cancelled; a run that carries
/// it stops, kills its own tool children and writes nothing more (ADR 0100). The blocking
/// operation is awaited even then: returning while it still ran would let a `fix` write after the
/// caller was told it had stopped.
async fn run_controlled<F, T>(operation: F, cancelled: impl Future<Output = ()>) -> Result<T, ErrorData>
where
    F: FnOnce() -> Result<T, ErrorData> + Send + 'static,
    T: Send + 'static,
{
    let (context, control) = run_context();
    let mut handle = tokio::task::spawn_blocking(with_span(tracing::Span::current(), move || {
        let _entered = context.enter();
        operation()
    }));
    tokio::pin!(cancelled);
    tokio::select! {
        joined = &mut handle => join_blocking(joined),
        () = &mut cancelled => {
            control.cancel();
            join_blocking(handle.await)
        }
    }
}

/// A usage error as the tool's answer: an `isError` result the model reads and corrects, where
/// a JSON-RPC error would reach most clients as a transport failure.
fn usage(message: &str, arguments: &JsonObject) -> CallToolResponse {
    CallToolResponse::Complete(usage_result(message, arguments::text_repr(arguments)))
}

impl PolyMcpServer {
    /// Build a server over the host's services, optionally pinning a config file used for every
    /// request that does not name its own.
    pub fn new(caller: Arc<dyn ServiceCaller>, config_override: Option<PathBuf>) -> Self {
        Self::with_executable_watch(caller, config_override, ExecutableWatch::capture())
    }

    /// Build a server watching a specific executable rather than the running
    /// one.
    ///
    /// [`new`](Self::new) is the normal entry point. This takes the watch as an
    /// explicit dependency for an embedder that knows which file backs the
    /// server — a supervisor watching the binary it launched, or a harness
    /// exercising the replaced-underneath-a-running-server path.
    pub fn with_executable_watch(
        caller: Arc<dyn ServiceCaller>,
        config_override: Option<PathBuf>,
        executable: ExecutableWatch,
    ) -> Self {
        let backend = Backend::new(caller);
        install_host_metadata(&backend);
        Self {
            backend,
            task_manager: TaskManager::new(),
            config_override,
            executable,
            cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The four tool definitions, in listing order.
    pub fn tools(&self) -> Vec<Tool> {
        params::definitions().to_vec()
    }

    /// Names of every registered tool.
    pub fn tool_names(&self) -> Vec<String> {
        self.tools().into_iter().map(|tool| tool.name.to_string()).collect()
    }

    /// `(read_only_hint, destructive_hint)` for a named tool, if registered.
    pub fn tool_hints(&self, name: &str) -> Option<(Option<bool>, Option<bool>)> {
        self.get_tool(name).map(|tool| {
            let annotations = tool.annotations.as_ref();
            (
                annotations.and_then(|a| a.read_only_hint),
                annotations.and_then(|a| a.destructive_hint),
            )
        })
    }

    /// Run `work` as an async Task with an unlimited TTL — the whole-project phase can
    /// legitimately run for minutes, past the default TTL that would otherwise mark it failed.
    ///
    /// `tasks/cancel` only records the intent (rmcp acknowledges it immediately and aborts
    /// nothing), so the body bridges the task's cancellation to the run's stop handle and settles
    /// as `cancelled` instead of finishing the work anyway (SEP-2663).
    fn spawn_task<F>(&self, status: String, work: F) -> CallToolResponse
    where
        F: FnOnce() -> Result<CallToolResult, ErrorData> + Send + 'static,
    {
        let cancels = Arc::clone(&self.cancels);
        // Captured here: `spawn`'s body runs later, on a task of its own, with no span of this
        // request entered.
        let span = tracing::Span::current();
        let task = self.task_manager.spawn(
            TaskOptions::new().with_ttl_ms(None).with_status_message(status),
            move |ctx| {
                let task_id = ctx.task_id().to_owned();
                let (context, control) = run_context();
                cancels
                    .lock()
                    .expect("cancel map lock poisoned")
                    .insert(task_id.clone(), control.clone());
                // A cancel that arrived between `spawn` and this point set the context flag before
                // the work started; cancelling here means nothing is ever written for it.
                if ctx.is_cancel_requested() {
                    control.cancel();
                }
                Box::pin(async move {
                    let mut handle = tokio::task::spawn_blocking(with_span(span, move || {
                        let _entered = context.enter();
                        work()
                    }));
                    let outcome = tokio::select! {
                        joined = &mut handle => joined
                            .map_err(|error| {
                                TaskExit::Error(ErrorData::internal_error(
                                    format!("task panicked: {error}"),
                                    None,
                                ))
                            })?
                            .map_err(TaskExit::Error),
                        () = ctx.cancelled() => {
                            control.cancel();
                            // Let the run observe the stop before the task settles: a `fix` still
                            // running would write after the client was told it stopped.
                            let _ = handle.await;
                            Err(TaskExit::Cancelled)
                        }
                    };
                    cancels.lock().expect("cancel map lock poisoned").remove(&task_id);
                    outcome
                })
            },
        );
        CallToolResponse::Task(rmcp::model::CreateTaskResult::new(task))
    }

    /// Why the server must not answer, when the executable it runs from is no
    /// longer the file on disk.
    ///
    /// An MCP server is long-lived **by design** and has no expiry: on macOS the
    /// kernel keeps a deleted inode alive for as long as a process holds it, so
    /// a server started before an upgrade keeps serving the pre-upgrade build
    /// indefinitely — answering, plausibly, with behaviour that was fixed hours
    /// ago. Refusing is the only outcome a caller cannot mistake for a result.
    fn stale(&self) -> Option<String> {
        let staleness = self.executable.check()?;
        let message = self.executable.stale_message(staleness);
        // Also surface it on stderr, once, for whoever is reading the server's
        // log rather than the tool result.
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| eprintln!("poly mcp: {message}"));
        Some(message)
    }

    /// The `stale` failure as the tool's answer when the server must not answer (see
    /// [`Self::stale`]): an `isError` result the model reads, not a JSON-RPC error a client
    /// surfaces as a transport failure.
    fn refuse_if_stale(&self, arguments: &JsonObject) -> Option<CallToolResponse> {
        self.stale().map(|message| {
            CallToolResponse::Complete(failure_result(
                FailureKind::Stale,
                &message,
                arguments::text_repr(arguments),
            ))
        })
    }
}

impl ServerHandler for PolyMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("poly-mcp", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // A caller that carries a W3C trace (SEP-414) gets its call as a child of its own trace.
        // The field is inert unless an embedder installed an OpenTelemetry layer, and the layer
        // that reads it lives in `poly-cli`; this crate links no exporter (ADR 0109).
        let span = call_span(&request.name, &context.meta);
        use tracing::Instrument as _;
        let inner = async move {
            // Only a tool that does not exist is a protocol error. Everything wrong with the
            // arguments of one that does is a `usage` result (see [`arguments`]).
            let Some(tool) = params::definitions().iter().find(|tool| tool.name == request.name) else {
                return Err(ErrorData::invalid_params(
                    format!("unknown tool `{}`", request.name),
                    None,
                ));
            };
            let raw = request.arguments.unwrap_or_default();
            match tool.name.as_ref() {
                INFO => {
                    let args: InfoParams = match arguments::parse(tool, &raw) {
                        Ok(args) => args,
                        Err(message) => return Ok(usage(&message, &raw)),
                    };
                    // Staleness is answered per topic: `version` is the topic that *explains* a
                    // stale server, and refusing it would leave a caller with no diagnosis.
                    self.run_info(args, &raw).await.map(CallToolResponse::Complete)
                }
                CHECK | FIX => {
                    if let Some(refusal) = self.refuse_if_stale(&raw) {
                        return Ok(refusal);
                    }
                    match arguments::parse::<RunParams>(tool, &raw) {
                        Ok(args) => self.run_tool(args, &raw, &context, tool.name == FIX).await,
                        Err(message) => Ok(usage(&message, &raw)),
                    }
                }
                _ => {
                    if let Some(refusal) = self.refuse_if_stale(&raw) {
                        return Ok(refusal);
                    }
                    match arguments::parse::<ManageParams>(tool, &raw) {
                        Ok(args) => self.run_manage(args, &raw, &context).await,
                        Err(message) => Ok(usage(&message, &raw)),
                    }
                }
            }
        };
        inner.instrument(span).await
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult {
            result_type: Some(ResultType::COMPLETE),
            tools: self.tools(),
            meta: None,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
        })
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools().into_iter().find(|tool| tool.name == name)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult {
            result_type: Some(ResultType::COMPLETE),
            resources: resources::list(),
            meta: None,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        match resources::read(&request.uri) {
            Some(contents) => Ok(ReadResourceResult::new(vec![contents]).into()),
            None => Err(ErrorData::resource_not_found(
                format!("no resource `{}`", request.uri),
                None,
            )),
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.task_manager.get_task(&request.task_id).map(GetTaskResult::new)
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.task_manager.update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        if let Some(control) = self
            .cancels
            .lock()
            .expect("cancel map lock poisoned")
            .get(&request.task_id)
        {
            control.cancel();
        }
        self.task_manager.cancel_task(&request.task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};

    use tracing::Subscriber;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::Context;
    use tracing_subscriber::prelude::*;

    /// Records every field of every span created under it.
    #[derive(Clone, Default)]
    struct Fields(Arc<Mutex<Vec<(String, String)>>>);

    impl<S: Subscriber> Layer<S> for Fields {
        fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, _id: &tracing::Id, _ctx: Context<'_, S>) {
            let mut visitor = Capturing(self.0.clone());
            attrs.record(&mut visitor);
        }
    }

    struct Capturing(Arc<Mutex<Vec<(String, String)>>>);

    impl Visit for Capturing {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0
                .lock()
                .expect("fields")
                .push((field.name().to_owned(), value.to_owned()));
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .lock()
                .expect("fields")
                .push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    /// One recorded span: its name, and its parent's name when it had one.
    type ParentRow = (String, Option<String>);

    /// Records each span's name and its parent's name, as one subscriber sees them.
    #[derive(Clone, Default)]
    struct Parents(Arc<Mutex<Vec<ParentRow>>>);

    impl<S: Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>> Layer<S> for Parents {
        fn on_new_span(&self, _attrs: &tracing::span::Attributes<'_>, id: &tracing::Id, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(id) else {
                return;
            };
            let parent = span.parent().map(|parent| parent.name().to_owned());
            self.0.lock().expect("parents").push((span.name().to_owned(), parent));
        }
    }

    /// A blocking hand-off must keep the MCP call as the parent of the spans it creates: a new
    /// thread has no span entered, so without the capture they export as separate roots.
    #[test]
    fn blocking_work_stays_under_the_mcp_call() {
        use tracing::Instrument as _;

        let parents = Parents::default();
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(parents.clone()))
            .expect("the test installs the process subscriber");

        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        let call = tracing::info_span!("test.mcp.call", tool = "check");
        runtime.block_on(
            async {
                run_blocking(|| {
                    tracing::info_span!("test.blocking.child").in_scope(|| {});
                    Ok::<(), ErrorData>(())
                })
                .await
                .expect("blocking work");
                run_controlled(
                    || {
                        tracing::info_span!("test.controlled.child").in_scope(|| {});
                        Ok::<(), ErrorData>(())
                    },
                    std::future::pending::<()>(),
                )
                .await
                .expect("controlled work");
            }
            .instrument(call),
        );

        let parents = parents.0.lock().expect("parents");
        for child in ["test.blocking.child", "test.controlled.child"] {
            let parent = parents
                .iter()
                .find(|(name, _)| name == child)
                .and_then(|(_, parent)| parent.as_deref());
            assert_eq!(
                parent,
                Some("test.mcp.call"),
                "{child} lost the call span as its parent: {parents:?}"
            );
        }
    }

    #[test]
    fn meta_traceparent_becomes_a_span_field() {
        let mut meta = RequestMetaObject::default();
        meta.set_traceparent("00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01");
        meta.set_tracestate("vendor=value");
        let fields = Fields::default();
        let subscriber = tracing_subscriber::registry().with(fields.clone());

        tracing::subscriber::with_default(subscriber, || {
            let span = call_span("check", &meta);
            span.in_scope(|| {});
        });

        let fields = fields.0.lock().expect("fields");
        assert!(
            fields
                .iter()
                .any(|(name, value)| name == "traceparent" && value.ends_with("00f067aa0ba902b7-01")),
            "traceparent field: {fields:?}"
        );
        assert!(
            fields
                .iter()
                .any(|(name, value)| name == "tracestate" && value == "vendor=value"),
            "tracestate field: {fields:?}"
        );
    }
}
