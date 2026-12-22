//! A [`tower::Service`] adapter over [`polylint_sdk::Linter`].
//!
//! [`RunService`] turns one lint or format run into a `tower` service, so a host already built on
//! `tower` composes the concerns a long-running async frontend needs — a timeout, a concurrency
//! limit, tracing, retries — with the layers it already uses. The adapter is deliberately a
//! separate, optional crate: `poly-core`, `poly-host-services` and `polylint-sdk` stay synchronous
//! and free of `tokio` and `tower`.
//!
//! # One service per operation
//!
//! The wire request [`RunCall`](poly_frontend_api::wire::RunCall) does not name the operation, so
//! a [`RunService`] is built for one of them. Everything else is per call: the service holds the
//! long-lived [`Linter`](polylint_sdk::Linter) and each `Service::call` is exactly one run.
//!
//! ```
//! # #[cfg(feature = "all-engines")] {
//! use std::time::Duration;
//!
//! use polylint_sdk::{Linter, TrustMode};
//! use polylint_service::RunService;
//! use poly_frontend_api::wire::{RunCall, RunRequest};
//! use tower::{Service, ServiceBuilder, ServiceExt};
//!
//! // A fixture outside this checkout, so the run discovers no repository config.
//! let dir = tempfile::tempdir().expect("the fixture directory");
//! std::fs::write(dir.path().join("app.py"), "import os\n").expect("the fixture file");
//!
//! let runtime = tokio::runtime::Builder::new_current_thread()
//!     .enable_all()
//!     .build()
//!     .expect("a Tokio runtime");
//! runtime.block_on(async {
//!     let linter = Linter::builder(TrustMode::Enforce).offline(true).build();
//!     let mut service = ServiceBuilder::new()
//!         .timeout(Duration::from_secs(30))
//!         .concurrency_limit(4)
//!         .service(RunService::lint(linter).with_root(dir.path()));
//!
//!     let call = RunCall {
//!         request: RunRequest {
//!             paths: vec![dir.path().display().to_string()],
//!             no_cache: true,
//!             ..RunRequest::default()
//!         },
//!         ..RunCall::default()
//!     };
//!     let reply = service
//!         .ready()
//!         .await
//!         .expect("a ready service")
//!         .call(call)
//!         .await
//!         .expect("the run");
//!     println!("{}", reply.json);
//! });
//! # }
//! ```
//!
//! # Runtime
//!
//! The adapter needs a Tokio runtime: a run is blocking and CPU-bound, so
//! [`Service::call`](tower::Service::call) starts it on [`tokio::task::spawn_blocking`] and
//! completes the returned future when the blocking task finishes. A `timeout` layer also needs
//! Tokio's time driver.
//!
//! # Cancellation
//!
//! `tower` layers stop *polling* a future; they cannot stop a blocking run on their own. Every call
//! therefore carries a [`RunControl`](polylint_sdk::RunControl) and a guard that cancels it when the
//! future is dropped before it completes. A `tower` timeout or a dropped client request really stops
//! the run at its next checkpoint. The guard is disarmed once the blocking task reports its result,
//! so a completed call is never cancelled after the fact.
//!
//! A cancelled call has **no reply**: the future is gone, and the caller gets whatever the layer
//! that dropped it returns (`tower::timeout::error::Elapsed`, or the disconnect's own error). The
//! SDK request holds a read-only clone and the guard the other, which drops with the future — and
//! the adapter sets no deadline, so nothing can stop the run while the future is alive.
//! [`Error::Run`] wrapping [`Error::Stopped`](polylint_sdk::Error::Stopped) is therefore mapped for
//! completeness, not something a `tower` layer produces here.
//!
//! # A timed-out mutating call may still write
//!
//! Cancellation is cooperative: the run reads the control between files, between phases and before
//! every write. A call that times out while mutating (`apply: true`) can therefore keep writing
//! until its next checkpoint, after the timeout has already answered. Do not put a retry policy
//! around `apply: true`: the next attempt starts on a tree the previous one may still be changing.
//! `poly-mcp` waits for its blocking task for the same reason. A dry run has no such overlap.
//!
//! # Admission control
//!
//! Concurrency is a layer in front of the service, not a field on it:
//! `ServiceBuilder::new().concurrency_limit(n).service(adapter)`. The worker budget inside a run
//! stays the SDK's [`LinterBuilder::workers`](polylint_sdk::LinterBuilder::workers); the two bound
//! different resources (runs in flight and threads inside one run).
//!
//! The service's `poll_ready` is always ready, so readiness carries no backpressure: a `LoadShed`
//! layer directly above it never sheds anything. Stack it over a concurrency limit —
//! `ServiceBuilder::new().load_shed().concurrency_limit(n)` — whose pending readiness is what it
//! observes.
//!
//! # Wire options
//!
//! The adapter maps the request fields the SDK can represent. A field that would change what the
//! run does but has no SDK equivalent — `workspace`, `include_excluded`, `fix_generated`,
//! `show_suppressed`, `unsafe_fixes`, a non-default `install` or `on_missing` — is refused with
//! [`Error::Unsupported`] rather than silently ignored, so a host cannot receive a green result
//! that verified less than it asked for.
//!
//! # Cargo features and MSRV
//!
//! `all-engines` (the default) links every engine family `poly-core` carries: the dev and test
//! shape. `--no-default-features` links no engine family at all — formatting falls to the
//! tree-sitter generic tier and every outside engine is a downloadable component. `core` is the
//! release shape (ADR 0043): the quality tier is linked and every other engine is a component.
//! Only the shape-independent tests run in a reduced build; the integration tests that drive
//! engines are gated on `all-engines`.
//!
//! The MSRV is the workspace's `rust-version` (`1.100`).
//!
//! # Versioning
//!
//! The crate is `publish = false` with the rest of the workspace and is not on crates.io yet, so it
//! follows the workspace version. The surface is meant to be stable once it is published: removing
//! or renaming an item — a public field included — is a breaking change. The decision and the
//! cancellation contract are ADR 0112; the SDK it wraps is ADR 0110.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod future;
mod service;

pub use error::Error;
pub use future::RunFuture;
pub use service::{Operation, RunService};
