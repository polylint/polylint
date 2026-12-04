//! Core engine for `poly`: a universal, zero-dependency linter/formatter that
//! wraps best-in-class tools as in-process Rust backends behind a single
//! [`Engine`] trait.
//!
//! Architecture (see the project plan): files are discovered, routed to backends
//! via the registry, run in parallel ([`runner`], rayon), cached by content hash
//! (blake3), and reported ([`report`]).
//!
//! New backends implement [`engine::Engine`] and are wired into the registry.
//! The tree-sitter generic tier serves any language without a native backend.
//!
//! Result caching is provided by the shared `poly-cache` crate. The `engines`
//! and `discover` modules are `#[doc(hidden)]`: they are reachable for the
//! in-crate integration tests but are not part of the stable public API.
//! `registry` is crate-private. Downstream consumers use the curated re-exports
//! below plus [`lint`] / [`format()`].
//!
//! # Cargo features
//!
//! The registry, runner, config, cache and report code, the tree-sitter generic tier and the
//! catalog / native-toolchain tiers are always compiled. Each heavy in-process engine family is
//! behind an `engine-*` feature (`engine-python`, `engine-php`, `engine-sql`,
//! `engine-nix`, `engine-typos`, `engine-quality`, `engine-astgrep`,
//! `engine-uncomment`, `engine-dockerfile`, `engine-dotenv`, `engine-ini`, `engine-hcl`,
//! `engine-graphql`, `engine-typst`, `engine-latex`, `engine-lua`); `all-engines` (the default) enables all of them. A language whose engine is
//! compiled out is served by the tree-sitter generic tier. The web, biome and ruby families have no
//! feature here: their upstream crates are git pins that live in the `components/` workspace, and a
//! core build reaches them as downloadable components (the bundled binary supplies them through
//! [`register_engine_provider`]).
//!
//! [`lint`] and [`format()`] return only the per-file results and **drop** the
//! per-file failures the run recorded, so a file an engine failed on is simply
//! absent from what they return — indistinguishable from one that was checked
//! and found clean. Any caller that gates on the outcome must use [`lint_run`] /
//! [`format_run`] and inspect [`LintRun::errors`] / [`FormatRun::errors`].

pub mod baseline;
pub mod children;
pub mod component_wire;
pub mod components;
pub mod config;
pub mod config_schema;
pub mod config_validate;
pub mod defaults;
#[doc(hidden)]
pub mod discover;
pub mod engine;
pub(crate) mod engine_guard;
#[doc(hidden)]
pub mod engines;
pub(crate) mod filter;
pub(crate) mod finding_ids;
mod fingerprint;
pub use poly_engine_api::host_hooks;
pub mod language;
pub(crate) mod project;
pub mod propagation;
pub(crate) mod registry;
pub mod report;
#[doc(hidden)]
pub mod resolve;
pub mod rule_listing;
pub mod runner;
pub mod source_tree;
pub mod telemetry;
pub mod tempreg;
pub mod timings;
pub(crate) mod tool_run;
pub use tool_run::LocalProcess;

pub use config::{Config, Kind};
pub use discover::{DiscoveryReport, ExcludedDirectory, ExcludedRule};
pub use engine::{
    Applicability, BatchSupport, Capabilities, Diagnostic, Edit, Engine, EngineSource, EngineSourceBuilder,
    EngineSourceError, EngineSources, Fix, FormatOutput, Severity, SharedEngine, SourceFile, Span,
};
pub use fingerprint::ConfigFingerprint;
pub use language::Language;
#[doc(hidden)]
pub use registry::registered_engines;
pub use registry::{
    EngineProvider, ProviderRegistrationError, engine_languages, engine_versions, register_engine_provider,
};
pub use report::Verbosity;
pub use resolve::{ConfigSet, ExcludeRule};
pub use runner::{
    COMPONENT_MISSING_SKIP_PREFIX, DISABLED_SKIP_PREFIX, DegradedKind, DegradedTool, EngineDebug, ErrorKind,
    FILTERED_SKIP, FileOutcome, FormatError, FormatResult, FormatRun, GENERATED_SKIP, LOCKFILE_SKIP, LintError,
    LintResult, LintRun, MISSING_TOOL_REASON, NEEDS_FILESYSTEM_SKIP, NO_ENGINE_SKIP, NO_LINT_RULES_SKIP_PREFIX, Phase,
    PhaseEvent, RunDebug, RunEvents, RunOptions, SkipKind, SkippedFile, SuppressedDiagnostic, SuppressedFinding,
    SuppressionReason, UnknownEngine, format, format_run, is_withdrawal_reason, lint, lint_run, needs_components,
};
#[cfg(feature = "engine-quality")]
pub use runner::{FileMetrics, MetricsRun, metrics_run};
pub use source_tree::{FsTree, MemTree, SourceTree};
