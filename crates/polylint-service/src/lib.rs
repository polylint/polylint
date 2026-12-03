//! A [`tower::Service`] adapter over [`polylint_sdk::Linter`].
//!
//! [`RunService`] turns one lint or format run into a `tower` service, so a host already built on
//! `tower` composes the concerns a long-running async frontend needs — a timeout, a concurrency
//! limit, load shedding, tracing, retries — with the layers it already uses. The adapter is
//! deliberately a separate, optional crate: `poly-core`, `poly-host-services` and `polylint-sdk`
//! stay synchronous and free of `tokio` and `tower`.
//!
//! # One service per operation
//!
//! The wire request [`RunCall`](poly_frontend_api::wire::RunCall) does not name the operation, so
//! a [`RunService`] is built for one of them. Everything else is per call: the service holds the
//! long-lived [`Linter`](polylint_sdk::Linter) and each `Service::call` is exactly one run.
//!
//! ```
//! # use std::time::Duration;
//! use polylint_sdk::{Linter, TrustMode};
//! use polylint_service::RunService;
//! use poly_frontend_api::wire::{RunCall, RunRequest};
//! use tower::{Service, ServiceBuilder, ServiceExt};
//!
//! # async fn example() {
//! let linter = Linter::builder(TrustMode::Enforce).offline(true).build();
//! let mut service = ServiceBuilder::new()
//!     .timeout(Duration::from_secs(30))
//!     .concurrency_limit(4)
//!     .service(RunService::lint(linter));
//!
//! let call = RunCall {
//!     request: RunRequest {
//!         paths: vec!["src".to_owned()],
//!         ..RunRequest::default()
//!     },
//!     ..RunCall::default()
//! };
//! let reply = service
//!     .ready()
//!     .await
//!     .expect("a ready service")
//!     .call(call)
//!     .await
//!     .expect("the run");
//! println!("{}", reply.json);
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
//! future is dropped before it completes. A `tower` timeout, load shedding or a dropped client
//! request really stops the run at its next checkpoint. The guard is disarmed once the blocking
//! task reports its result, so a completed call is never cancelled after the fact.
//!
//! Two shapes of stop are therefore possible, and they are different:
//!
//! - **The future is dropped** (timeout, disconnect): there is no reply, because the future is
//!   gone; the run behind it stops as soon as it reaches a checkpoint.
//! - **The run observes a stop and returns**: the call completes with
//!   [`Error::Run`] wrapping [`Error::Stopped`](polylint_sdk::Error::Stopped), which is the
//!   answer for anything that stopped the control while the future was still alive.
//!
//! # Admission control
//!
//! Concurrency is a layer in front of the service, not a field on it:
//! `ServiceBuilder::new().concurrency_limit(n).service(adapter)`. The worker budget inside a run
//! stays the SDK's [`LinterBuilder::workers`](polylint_sdk::LinterBuilder::workers); the two bound
//! different resources (runs in flight and threads inside one run).
//!
//! # Wire options
//!
//! The adapter maps the request fields the SDK can represent. A field that would change what the
//! run does but has no SDK equivalent — `workspace`, `include_excluded`, `fix_generated`,
//! `show_suppressed`, `unsafe_fixes`, a non-default `install` or `on_missing` — is refused with
//! [`Error::Unsupported`] rather than silently ignored, so a host cannot receive a green result
//! that verified less than it asked for.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod future;
mod service;

pub use error::Error;
pub use future::RunFuture;
pub use service::{Operation, RunService};
