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
//! [`CacheStore`], a [`ComponentServices`] host and index, a [`ToolExecutor`] and the worker-budget
//! size — and each call builds a fresh per-run context (ADR 0083), runs on its own worker pool, and
//! forgets the per-run memos afterwards. Sequential and concurrent calls on one handle therefore
//! behave like separate `poly` invocations.
//!
//! ```
//! # #[cfg(feature = "all-engines")] {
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
//! # }
//! # Ok::<(), polylint_sdk::Error>(())
//! ```
//!
//! Formatting is the same shape; nothing is written unless [`FormatRequest::write`] says so:
//!
//! ```
//! # #[cfg(feature = "all-engines")] {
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
//! # }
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
//! # Downloadable components and the component lock
//!
//! A downloadable engine component serves the files no linked engine does: the `web` component
//! serves JavaScript, TypeScript, JSON, CSS, HTML, Markdown, TOML and YAML. A build locates its
//! components through a *component lock*, `poly-components.lock.json`, which the release workflow
//! embeds at compile time (`POLY_COMPONENT_LOCK_FILE`). A program that depends on this crate as a
//! source dependency embeds none, so a run that needs a component fails closed with
//! [`Error::Component`], reading `incompatible: web: this build embeds no component lock`.
//!
//! Give the linter the lock at runtime with [`LinterBuilder::component_lock`]:
//!
//! ```
//! use polylint_sdk::{Linter, TrustMode};
//!
//! let linter = Linter::builder(TrustMode::Enforce)
//!     .component_lock("/opt/my-tool/poly-components.lock.json")
//!     .build();
//! # let _ = linter;
//! ```
//!
//! - **Source.** Take the `poly-components.lock.json` asset of the polylint GitHub release whose
//!   version equals this crate's version (`CARGO_PKG_VERSION` of the `polylint-sdk` you built). Ship
//!   it with your program or fetch it at start-up; the SDK reads it, never builds it.
//! - **Version match.** A component records the contract it was built against, and the lock records
//!   it per component. A lock from another release can name components that disagree with this build
//!   about that contract or about the engines they host. The contract is checked when the component
//!   is selected, before anything is downloaded, and a mismatch is reported as `incompatible` with
//!   both hashes. The engines a component hosts are only known once it is installed, so a lock from
//!   an adjacent release can still install a component and then fail its files with `describes itself
//!   differently from the index`: use the matching release.
//! - **Development locks.** The `dev-lock` feature makes a build read a lock from the file the
//!   `POLY_COMPONENT_DEV_LOCK` environment variable names; it is for testing a local component build,
//!   not for shipping.
//! - **Without a lock**, `[components] on_missing = "skip"` (a `poly.toml` key or the override
//!   `components.on_missing=skip`) lints what the build links and reports the rest as skipped.
//!
//! The component cache lives in the user's cache directory, and a run that is [`offline`](LinterBuilder::offline)
//! installs nothing.
//!
//! # A failed `write` or `fix` call may already have changed the tree
//!
//! [`FormatRequest::write`] and [`LintRequest::fix`] act as the run goes: a file is rewritten when
//! it is processed, not when the whole run succeeds. A call that then fails — [`Error::Component`]
//! for a component the run needed, [`Error::Stopped`], [`Error::Run`] — leaves the files it already
//! processed rewritten, and the error names none of them. Run the dry run first when that matters;
//! the per-request documentation spells out the guarantee.
//!
//! # Cargo features and MSRV
//!
//! There are three build shapes:
//!
//! - `all-engines` (the default) links every engine family `poly-core` carries: the dev and test
//!   shape, and the one the crate's own tests run under.
//! - `--no-default-features` links no engine family at all. Formatting falls to the tree-sitter
//!   generic tier and every outside engine is a downloadable component.
//! - `--features core` is the release shape on every triple except the bundled musl build
//!   (ADR 0043): poly's own quality rules are linked and every other engine is a downloadable
//!   component. Develop an embedder against this shape: a family the default links but the release
//!   does not is one a user of the published binary installs as a component.
//!
//! The examples above run under the default `all-engines` shape; a reduced build needs the
//! component that serves the language they name.
//!
//! The MSRV is the workspace's `rust-version` (`1.100`), and the crate follows the workspace
//! version while it is `publish = false`; its version policy is recorded in ADR 0110.
//!
//! # Versioning
//!
//! The crate is not published to crates.io yet; the name is available there and will be claimed
//! at publication. Everything re-exported here is the surface meant to be stable once it is —
//! public fields included: removing or renaming one is a breaking change here, and so is adding one
//! to a type that is not `#[non_exhaustive]`. The `poly-*` crates stay `publish = false` and free
//! to change only behind that boundary, so do not depend on them directly in code that embeds the
//! facade.

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod error;
mod inventory;
mod linter;
mod request;
mod run;

pub use error::Error;
pub use inventory::{FileDisposition, FileInventory, InventoryFile};
pub use linter::{Linter, LinterBuilder};
pub use request::{FormatRequest, LintRequest};

// The types the façade's signatures and results name, re-exported under stable names so an
// embedder never has to depend on a `poly-*` crate to call it or to read what it returns.
pub use poly_cache::CacheStore;
pub use poly_config::trust::TrustMode;
pub use poly_config::{RunControl, Stopped};
pub use poly_core::components::{ComponentServices, ComponentsReport, MissingComponent};
pub use poly_core::engine::BaselineState;
pub use poly_core::timings::{EngineTimings, PhaseTiming, TimingsReport};
pub use poly_core::{
    Applicability, ConfigFingerprint, DegradedTool, Diagnostic, DiscoveryReport, Edit, EngineDebug, ExcludedDirectory,
    ExcludedRule, Fix, FormatError, FormatResult, FormatRun, Language, LintError, LintResult, LintRun, RunDebug,
    Severity, SkippedFile, Span, SuppressedDiagnostic, SuppressedFinding, SuppressionReason,
};
pub use poly_engine_api::tool_executor::{ToolExecutor, ToolInvocation, ToolKind, ToolOutput};
