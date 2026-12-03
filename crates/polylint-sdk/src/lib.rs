//! Embed polylint: one long-lived [`Linter`] over poly's lint and format pipeline, with typed
//! errors.
//!
//! `poly-core` is poly's engine library, but every boundary in it answers with
//! `anyhow::Result` and its surface includes the engine registry and the runner's internals. This
//! crate is the supported embedding surface: a small, documented API whose everything else stays
//! free to change.
//!
//! # The handle
//!
//! [`Linter`] is `Send + Sync` and cheap to clone. It owns what is expensive to rebuild — a
//! [`CacheStore`], a [`ComponentServices`] host and index, a [`ToolExecutor`] and the
//! [`WorkerBudget`] size — and each call builds a fresh per-run context (ADR 0083), runs on its own
//! worker pool, and forgets the per-run memos afterwards. Sequential and concurrent calls on one
//! handle therefore behave like separate `poly` invocations.
//!
//! ```
//! use polylint_sdk::{LintRequest, Linter, TrustMode};
//!
//! let dir = std::env::temp_dir().join(format!("polylint-sdk-doc-{}", std::process::id()));
//! std::fs::create_dir_all(dir.join("src")).expect("the fixture directory");
//! std::fs::write(dir.join("src/app.py"), "import os\n").expect("the fixture file");
//!
//! let linter = Linter::builder(TrustMode::Enforce).build();
//! let run = linter.lint(LintRequest::new(["src"]).root(&dir).no_cache(true))?;
//! println!("checked {} file(s)", run.checked);
//! std::fs::remove_dir_all(&dir).expect("the fixture directory is removable");
//! # Ok::<(), polylint_sdk::Error>(())
//! ```
//!
//! Formatting is the same shape; nothing is written unless [`FormatRequest::write`] says so:
//!
//! ```
//! use polylint_sdk::{FormatRequest, Linter, TrustMode};
//!
//! let dir = std::env::temp_dir().join(format!("polylint-sdk-fmt-{}", std::process::id()));
//! std::fs::create_dir_all(&dir).expect("the fixture directory");
//! std::fs::write(dir.join("app.py"), "x  =  1\n").expect("the fixture file");
//!
//! let linter = Linter::builder(TrustMode::Enforce).build();
//! let run = linter.format(FormatRequest::new(["."]).root(&dir).no_cache(true))?;
//! assert!(run.results.iter().any(|result| result.changed));
//! std::fs::remove_dir_all(&dir).expect("the fixture directory is removable");
//! # Ok::<(), polylint_sdk::Error>(())
//! ```
//!
//! # Errors
//!
//! Every call returns [`Error`], a closed enum with `std::error::Error::source`:
//!
//! ```
//! use polylint_sdk::{Error, LintRequest, Linter, TrustMode};
//!
//! let linter = Linter::builder(TrustMode::Enforce).build();
//! let missing = linter.lint(LintRequest::new(["no-such-directory"]).no_cache(true));
//! assert!(matches!(missing, Err(Error::Paths { .. })));
//! ```
//!
//! A run that checked its files returns `Ok` however many findings it reports; a file an engine
//! failed on is in [`LintRun::errors`] / [`FormatRun::errors`]. Only a failure that stopped the run
//! from verifying its files becomes an `Err`.
//!
//! # Cargo features and MSRV
//!
//! `all-engines` (default) links every engine family `poly-core` carries, which is the dev and
//! test shape. `--no-default-features` gives the released core shape: the quality tier is linked
//! and every outside engine is a downloadable component. The MSRV is the workspace's
//! `rust-version` (`1.100`), and the crate follows the workspace version while it is `publish =
//! false`; its version policy is recorded in ADR 0110.
//!
//! # Versioning
//!
//! The crate is not published to crates.io yet. Everything re-exported here is the surface meant
//! to be stable once it is; the underlying crates remain `publish = false` and free to change,
//! so do not depend on them directly in code that embeds the facade.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod linter;
mod request;
mod run;

pub use error::Error;
pub use linter::{Linter, LinterBuilder};
pub use request::{FormatRequest, LintRequest};

// The types the façade's signatures name, re-exported under stable names so an embedder never has
// to depend on a `poly-*` crate to call it.
pub use poly_cache::CacheStore;
pub use poly_config::trust::TrustMode;
pub use poly_config::worker_budget::{WorkerBudget, WorkerSlots};
pub use poly_config::{RunControl, Stopped};
pub use poly_core::components::ComponentServices;
pub use poly_core::{FormatRun, LintRun};
pub use poly_engine_api::tool_executor::{ToolExecutor, ToolInvocation, ToolOutput};
