//! The `tower` service and the mapping from a wire request to an SDK request.

use std::path::{Path, PathBuf};
use std::task::{Context, Poll};

use poly_frontend_api::wire::{InstallMode, RunCall, RunReply, RunRequest};
use polylint_sdk::{FormatRequest, LintRequest, Linter, RunControl};
use tower::Service;

use crate::error::Error;
use crate::future::RunFuture;

/// The operation a [`RunService`] performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    /// Run `Linter::lint` (`lint.run`).
    Lint,
    /// Run `Linter::format` (`format.run`).
    Format,
}

/// A `tower::Service<RunCall>` over one long-lived [`Linter`].
///
/// The service is built for one [`Operation`]; each call is one run. It is `Clone` when its
/// `Linter` is, so a host can clone it per task or per connection.
///
/// # Runtime
///
/// A run is blocking and CPU-bound, so [`Service::call`] starts it on
/// [`tokio::task::spawn_blocking`]. The adapter needs a Tokio runtime; a `timeout` layer also needs
/// Tokio's time driver.
///
/// # Cancellation
///
/// Each call gets its own [`RunControl`](polylint_sdk::RunControl). Dropping the returned future
/// before it completes — what `tower`'s `Timeout` or a client disconnect do — cancels that
/// control, so the blocking run stops at its next checkpoint. A cancelled call has no reply: the
/// future is gone, so the caller gets the layer's own error, never a run result. The control is
/// private to the call and the adapter sets no deadline, so `Error::Run` wrapping the SDK's
/// `Error::Stopped` is not reachable through a `tower` layer.
///
/// Cancellation is cooperative: a call that times out while mutating (`apply: true`) may keep
/// writing until its next checkpoint, so a retry policy must not wrap one.
///
/// # Concurrency
///
/// Admission control belongs to a layer in front of the service:
/// `ServiceBuilder::new().concurrency_limit(n).service(adapter)`. The worker budget inside a run is
/// the SDK's `LinterBuilder::workers`. Readiness is always immediate, so a `LoadShed` layer needs a
/// concurrency limit beneath it to have anything to shed:
/// `ServiceBuilder::new().load_shed().concurrency_limit(n)`.
#[derive(Debug, Clone)]
pub struct RunService {
    linter: Linter,
    operation: Operation,
    root: Option<PathBuf>,
}

impl RunService {
    /// A service that lints (`lint.run`).
    #[must_use]
    pub fn lint(linter: Linter) -> Self {
        Self {
            linter,
            operation: Operation::Lint,
            root: None,
        }
    }

    /// A service that checks or applies formatting (`format.run`).
    #[must_use]
    pub fn format(linter: Linter) -> Self {
        Self {
            linter,
            operation: Operation::Format,
            root: None,
        }
    }

    /// Root every run at `root` instead of the process working directory.
    ///
    /// The wire request names no root, and the SDK refuses a path that resolves outside the
    /// root, so a host whose requests name directories other than its working directory sets the
    /// directory they live under here. Relative request paths resolve against it and reported
    /// paths are spelled relative to it.
    #[must_use]
    pub fn with_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = Some(root.into());
        self
    }

    /// The directory runs are rooted at, when one was set with [`RunService::with_root`].
    #[must_use]
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// The operation this service performs.
    #[must_use]
    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// The handle the service runs on.
    #[must_use]
    pub fn linter(&self) -> &Linter {
        &self.linter
    }
}

impl Service<RunCall> for RunService {
    type Response = RunReply;
    type Error = Error;
    type Future = RunFuture;

    /// Always ready: readiness is a concurrency limit's job, not this service's.
    ///
    /// There is therefore no backpressure here: a `LoadShed` layer directly above this service
    /// never sheds, because it only observes this readiness. Stack it over a concurrency limit —
    /// `load_shed().concurrency_limit(n)` — to shed on that layer's pending readiness.
    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    /// Start one run on a blocking task.
    ///
    /// # Panics
    ///
    /// Panics when called outside a Tokio runtime, because [`tokio::task::spawn_blocking`] needs
    /// one. A `tower` host already runs inside a runtime; a synchronous embedder uses the SDK
    /// directly.
    fn call(&mut self, call: RunCall) -> Self::Future {
        let control = RunControl::default();
        match Job::prepare(
            self.operation,
            self.linter.clone(),
            self.root.as_deref(),
            call,
            control.clone(),
        ) {
            Ok(job) => {
                // Started before the future is returned, so dropping it without polling still
                // cancels a run that has already begun. The blocking thread starts with no span
                // entered, so the call's span is carried explicitly; without it every span the
                // run opens would export as a new root.
                let span = tracing::Span::current();
                let handle = tokio::task::spawn_blocking(move || span.in_scope(|| job.execute()));
                RunFuture::spawned(handle, control)
            }
            Err(error) => RunFuture::failed(error),
        }
    }
}

/// One prepared run: what to run, on which handle, and how to render the reply.
struct Job {
    linter: Linter,
    request: Request,
    max_skips: Option<usize>,
}

enum Request {
    Lint(LintRequest),
    Format(FormatRequest),
}

impl Job {
    /// Map `call` onto the SDK request for `operation`.
    ///
    /// A wire field with no SDK equivalent is refused rather than dropped: this adapter is not a
    /// second run implementation, so it must not pretend an unsupported option took effect.
    fn prepare(
        operation: Operation,
        linter: Linter,
        root: Option<&Path>,
        call: RunCall,
        control: RunControl,
    ) -> Result<Self, Error> {
        let RunCall {
            request,
            apply,
            workspace,
        } = call;

        if workspace {
            return Err(Error::unsupported("workspace"));
        }
        validate(&request)?;

        let max_skips = request.max_skips;
        let request = match operation {
            Operation::Lint => Request::Lint(lint_request(request, apply, root, control)),
            Operation::Format => Request::Format(format_request(request, apply, root, control)),
        };

        Ok(Self {
            linter,
            request,
            max_skips,
        })
    }

    /// Run the request and render the wire reply.
    fn execute(self) -> Result<RunReply, Error> {
        match self.request {
            Request::Lint(request) => {
                let run = self.linter.lint(request)?;
                poly_host_services::lint_reply(&run, self.max_skips).map_err(|error| Error::reply(format!("{error:#}")))
            }
            Request::Format(request) => {
                let run = self.linter.format(request)?;
                poly_host_services::format_reply(&run, self.max_skips)
                    .map_err(|error| Error::reply(format!("{error:#}")))
            }
        }
    }
}

/// Refuse a wire field the SDK cannot represent.
fn validate(request: &RunRequest) -> Result<(), Error> {
    for (present, option) in [
        (request.include_excluded, "include_excluded"),
        (request.fix_generated, "fix_generated"),
        (request.show_suppressed, "show_suppressed"),
        (request.unsafe_fixes, "unsafe_fixes"),
    ] {
        if present {
            return Err(Error::unsupported(option));
        }
    }
    if request.install != InstallMode::Config {
        return Err(Error::unsupported("install"));
    }
    if request.on_missing.is_some() {
        return Err(Error::unsupported("on_missing"));
    }
    Ok(())
}

/// The SDK lint request a wire request stands for.
fn lint_request(request: RunRequest, apply: bool, root: Option<&Path>, control: RunControl) -> LintRequest {
    let mut built = LintRequest::new(request.paths)
        .exclude(request.exclude)
        .only(request.only)
        .skip(request.skip)
        .no_cache(request.no_cache)
        .debug(request.debug)
        .fix(apply)
        .control(control);
    if let Some(root) = root {
        built = built.root(root);
    }
    if let Some(config) = request.config {
        built = built.config(config);
    }
    if let Some(jobs) = request.jobs {
        built = built.jobs(jobs);
    }
    built
}

/// The SDK format request a wire request stands for.
fn format_request(request: RunRequest, apply: bool, root: Option<&Path>, control: RunControl) -> FormatRequest {
    let mut built = FormatRequest::new(request.paths)
        .exclude(request.exclude)
        .only(request.only)
        .skip(request.skip)
        .no_cache(request.no_cache)
        .debug(request.debug)
        .write(apply)
        .control(control);
    if let Some(root) = root {
        built = built.root(root);
    }
    if let Some(config) = request.config {
        built = built.config(config);
    }
    if let Some(jobs) = request.jobs {
        built = built.jobs(jobs);
    }
    built
}
