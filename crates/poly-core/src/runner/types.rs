//! The run's public data model: the options a caller passes in, and the
//! per-file and run-level records that come back out.
//!
//! Split from [`super`] so the pipeline file holds the pipeline. These types
//! are the API surface every front end (`poly lint`, the MCP server, a library
//! caller) serializes and asserts against, and they change for different
//! reasons than the code that fills them in.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use poly_cache::CacheStore;
use serde::Serialize;

use crate::components::ComponentsReport;
use crate::discover::DiscoveryReport;
use crate::engine::Diagnostic;
use crate::language::Language;
use crate::runner::{DegradedTool, SkippedFile, SuppressedDiagnostic};
use crate::timings::TimingsReport;

use super::events::RunEvents;

/// Options controlling a lint/format run.
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Collect per-phase and per-engine timings, returned on
    /// [`LintRun::timings`] / [`FormatRun::timings`] (`--timings`). Does not change
    /// what the run does.
    pub timings: bool,
    /// An observer of this run's progress: phases, per-file outcomes, the findings
    /// each file kept, and degraded tools.
    ///
    /// `None` — the default — reports nothing and costs one `Option` test per
    /// event. The sink runs on the run's worker threads; see [`RunEvents`].
    pub events: Option<Arc<dyn RunEvents>>,
    /// Bypass the content-hash result cache.
    pub no_cache: bool,
    /// Number of worker threads; `None` => all logical cores.
    pub jobs: Option<usize>,
    /// Extra gitignore-style exclude globs supplied at call time (CLI `--exclude`
    /// / MCP `exclude`), merged with the config's `[discovery] exclude`.
    pub exclude: Vec<String>,
    /// Apply the exclude set to explicitly named roots as well as to the walk.
    ///
    /// A hook is always handed explicit staged paths, so without this the
    /// repo's `[discovery] exclude` is silently inert exactly where it matters
    /// most. The CLI, hooks, and MCP turn this on by default.
    pub force_exclude: bool,
    /// Rewrite **hash-stamped** generated files too — the `--fix-generated`
    /// escape hatch.
    ///
    /// Off by default, and deliberately narrow. A file whose header stamps a
    /// `<project>:hash:<digest>` over its body is left alone by `poly fmt` and
    /// by `poly lint --fix` alike, because reformatting it invalidates the hash
    /// and the generator's verify step then reports drift on a file no human
    /// touched — a regen loop. A bare `DO NOT EDIT` banner makes no such claim,
    /// so it is rewritten like any other file; this flag has nothing to say
    /// about those.
    ///
    /// Orthogonal to [`generated`](RunOptions::generated), which decides whether
    /// poly examines the file at all. That one wins: there is nothing to rewrite
    /// in a file the run never checked.
    pub fix_generated: bool,
    /// Report the finding and the matched glob of every default path exclusion in
    /// [`LintRun::suppressed`] (`--show-suppressed`). Off, those entries keep the compact
    /// `path` / `code` / `reason` form: a rule's default exclusions can drop thousands of findings.
    /// Inline and `[per-file-ignores]` suppressions always carry the detail.
    pub show_suppressed: bool,
    /// Let `--fix` apply fixes marked [`Applicability::Unsafe`](crate::engine::Applicability::Unsafe)
    /// too (`--unsafe-fixes`).
    ///
    /// Off by default: `--fix` applies safe fixes only, plus the unsafe ones of an engine whose own
    /// `unsafe_fixes` option is on. On, it applies the first unsafe fix of a finding that has no safe
    /// one, for every engine. A [`Applicability::Suggestion`](crate::engine::Applicability::Suggestion)
    /// is never applied. Does not change what an engine reports, so it is not part of any cache key.
    pub unsafe_fixes: bool,
    /// Per-run override of `[discovery] generated` (`--skip-generated` /
    /// `--include-generated`).
    ///
    /// `None` — the default — defers to each config in the run, so a nested
    /// `poly.toml` (ADR 0018) governs its own subtree. `Some(false)` keeps
    /// machine-generated files out of both `lint` and `fmt`, reporting each as
    /// skipped; `Some(true)` forces them back in for a repository whose config
    /// opted out.
    pub generated: Option<bool>,
    /// When `true`, the caller supplied an explicit `--config <path>`: use that
    /// single config for every file and skip hierarchical (nested `poly.toml`)
    /// resolution (ADR 0018). Default `false` — scan for nested configs.
    pub explicit_config: bool,
    /// Resolver for `extends` bases (ADR 0020). When set, nested `poly.toml`
    /// files resolve their `extends` list (local or pinned remote git bases)
    /// through this resolver during the cascade. `None` => local-only resolution
    /// via `LocalPathResolver` (the default; no remote fetch).
    pub config_resolver: Option<Arc<dyn poly_config::BaseConfigResolver>>,
    /// Languages that **another phase of the same run** lints, outside the
    /// per-file tier.
    ///
    /// `poly lint` runs a whole-project phase (`cargo clippy` and any configured
    /// whole-project analysis job) that the per-file tier knows nothing about.
    /// Without this, a run that had just linted every `.rs` file with clippy also
    /// printed `no lint rules for Rust` against each of them — a statement its
    /// own output contradicted three lines later. The caller that orchestrates
    /// both phases is the only layer that can see both, so it declares the
    /// overlap here and the per-file tier stops calling those files skipped at
    /// all: the count, the note, the JSON payload and `--deny-skips` then agree
    /// by construction rather than by a display-time filter.
    ///
    /// Empty by default, so a library caller running only the per-file tier —
    /// and `poly lint --no-workspace`, where nothing else does lint Rust — keeps
    /// the accurate skip.
    pub externally_linted_languages: Vec<Language>,
    /// A worker pool the host owns, which an unrooted run executes inside with `install` instead
    /// of the global pool. `None` keeps the global pool (the CLI's path).
    ///
    /// Safe to share between unrooted runs because such a run pins nothing on a worker. A run with
    /// a [`root`](RunOptions::root) or a [`context`](RunOptions::context) needs a pool whose every
    /// worker pins that value for its whole life (ADR 0073, ADR 0083), so it builds one of its own
    /// and ignores this.
    pub pool: Option<Arc<rayon::ThreadPool>>,
    /// `--only` — restrict the run to engines with these names, by
    /// [`crate::engine::Engine::name`]. Empty means every routed engine.
    ///
    /// Narrows and never widens: an engine that the resolved config leaves off
    /// stays off when named here, so this cannot become a second way to enable
    /// a backend. A name no engine answers to fails the run rather than
    /// silently checking nothing.
    pub only: Vec<String>,
    /// `--skip` — drop engines with these names from the run. Empty drops
    /// nothing. Mutually exclusive with [`RunOptions::only`] at the CLI.
    pub skip: Vec<String>,
    /// `--on-missing` — what to do when a needed component is not available, overriding
    /// `[components] on_missing`. `None` leaves the config in charge.
    pub on_missing: Option<poly_config::v2::OnMissing>,
    /// Whether a missing component may be downloaded, overriding `[components] install`. `None`
    /// leaves the config in charge. `--offline` still wins.
    pub install: Option<poly_config::v2::ComponentInstallPolicy>,
    /// Where the run keeps its results, in place of the on-disk cache.
    ///
    /// `None` — the default — is the local directory cache (`[cache] dir`, else the per-user cache
    /// of the checkout). A store given here is used unless the cache is off (`--no-cache`,
    /// `[cache] enabled = false`); then the run uses none. A store without a local fast path
    /// ([`CacheStore::local`]) is keyed by content hash only, and runs project checks and engines
    /// without a cache directory. A failed write is logged once and the run goes on. The store is
    /// a trust boundary the supplier owns; see [`CacheStore`].
    pub cache_store: Option<Arc<dyn CacheStore>>,
    /// The directory the run is rooted at, standing in for the process working
    /// directory (ADR 0073). `None` — the CLI's default — is the working directory.
    ///
    /// With a root, the run is what a `poly` child started there would do: relative
    /// `paths` resolve against it, every working-directory read below the runner
    /// (exclude and per-file-ignore bases, project roots, native and recipe tool
    /// anchors, the cache) answers it, tools start in it, and the paths and messages
    /// the run reports are spelled relative to it. `poly hooks` roots a `lint` or `fmt`
    /// hook at the staged snapshot this way instead of starting a child.
    pub root: Option<PathBuf>,
    /// The per-run state and policy (trust mode, offline mode, `--set` overrides) that replace the
    /// process-wide statics for this run. `None` — the CLI's default — reads the process's, exactly as
    /// before.
    ///
    /// With a context the run executes on a worker pool of its own, every worker of which has the
    /// context pinned, so overlapping runs in one process cannot see each other's. A caller that
    /// loads the run's [`Config`](crate::Config) should do so with the context entered
    /// ([`RunContext::enter`](poly_config::RunContext::enter)), so the load reads it too.
    ///
    /// The context also carries the component host and index a run uses, when it sets them: see
    /// [`ComponentServices`](crate::components::ComponentServices). `None` — the CLI's default —
    /// builds a host per run from the embedded lock, as before.
    pub context: Option<Arc<poly_config::RunContext>>,
    /// The sources the run reads, when they are not the filesystem (ADR 0102).
    ///
    /// `None` — the default — is [`FsTree`](crate::source_tree::FsTree), which is exactly the
    /// behaviour every run had before. `Some(_)` carries a tree such as
    /// [`MemTree`](crate::source_tree::MemTree): discovery, config resolution and every in-process
    /// engine read through it, and a run over it executes on a worker pool of its own with the tree
    /// pinned. Files an engine would need a real path for are reported as skipped with
    /// [`NEEDS_FILESYSTEM_SKIP`](crate::runner::NEEDS_FILESYSTEM_SKIP), never silently dropped.
    pub source_tree: Option<Arc<dyn crate::source_tree::SourceTree>>,
}

// Written by hand because rayon's `ThreadPool` does not implement `Debug`; it is reported as its
// thread count so the rest of the struct keeps the derived shape.
impl fmt::Debug for RunOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunOptions")
            .field("timings", &self.timings)
            .field("no_cache", &self.no_cache)
            .field("jobs", &self.jobs)
            .field("exclude", &self.exclude)
            .field("force_exclude", &self.force_exclude)
            .field("fix_generated", &self.fix_generated)
            .field("generated", &self.generated)
            .field("explicit_config", &self.explicit_config)
            .field("config_resolver", &self.config_resolver)
            .field("externally_linted_languages", &self.externally_linted_languages)
            .field("only", &self.only)
            .field("skip", &self.skip)
            .field("on_missing", &self.on_missing)
            .field("install", &self.install)
            .field("root", &self.root)
            .field("context", &self.context)
            .field("pool", &self.pool.as_ref().map(|pool| pool.current_num_threads()))
            .finish()
    }
}

/// Per-engine debug record for one file. Collected only when debug output is
/// requested (`--debug`); never built on the default hot path.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct EngineDebug {
    /// Backend that produced this record.
    pub engine: String,
    /// Wrapped tool/crate version (matches the cache-key component).
    pub version: String,
    /// Wall-clock time the engine spent on this file, in milliseconds. Zero for
    /// a cache hit or a batched answer (the engine did not run for this file
    /// alone).
    pub duration_ms: f64,
    /// Whether the result came from the content-hash cache. Never true under
    /// `--no-cache`.
    pub cache_hit: bool,
    /// Whether the result came from one batched invocation covering many files
    /// (a recipe tool's per-module run), computed in this run rather than read
    /// from the cache. Omitted from JSON when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub batched: bool,
    /// Whether the engine was called but had nothing to check this file with: it
    /// holds no rule that applies to it, or its host tool is missing. An engine whose
    /// own file filter excludes the path has no record. Omitted from JSON when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
}

/// Per-file debug data surfaced under `--debug`: cache hit/miss and timing for
/// each engine that ran. Populated only when debug collection is enabled.
#[derive(Debug, Clone, Serialize, Default)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RunDebug {
    /// One entry per engine evaluated for the file.
    pub engines: Vec<EngineDebug>,
}

/// Serde predicate: omit a zero count so a run that fixed nothing keeps exactly
/// the JSON shape consumers already parse.
fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Per-file lint outcome.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LintResult {
    /// File that was linted.
    pub path: PathBuf,
    /// Diagnostics from all backends for this file.
    pub diagnostics: Vec<Diagnostic>,
    /// Diagnostics this file produced and a suppression mechanism then dropped.
    ///
    /// Not serialized per file: every entry already names its own `path`, so
    /// the run-level [`LintRun::suppressed`] list carries the same information
    /// without repeating the record's path on each one. This field is the
    /// per-file carrier the runner aggregates that list from before it trims
    /// empty file results.
    #[serde(skip)]
    pub suppressed: Vec<SuppressedDiagnostic>,
    /// Set when `--fix` was requested but withheld because the file announces
    /// itself as machine-generated. The diagnostics are still reported.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fix_withheld_generated: bool,
    /// How many diagnostics `--fix` resolved by rewriting this file.
    ///
    /// A `--fix` run reports the diagnostics that *remain*, which for a fully
    /// fixed file is none — so the run printed `No issues found.` while it was
    /// rewriting files on disk, and a consumer whose autofix destroyed content
    /// had nothing in the output pointing at the run that did it. This is the
    /// count of what the run *did*, kept alongside what it found.
    #[serde(skip_serializing_if = "is_zero")]
    pub fixed: usize,
    /// Why no lint rules were applied to this file, when none were.
    ///
    /// Set by the runner when the file's language has no backend carrying rules
    /// for it (`no lint rules for Kotlin`), and by the JSON/TOON renderers on
    /// the synthetic entries they append for paths no engine covers at all (see
    /// [`crate::report::report_lint_json_run`]) — that is what lets a consumer
    /// assert on the skipped *set* structurally instead of scraping the human
    /// summary.
    ///
    /// `diagnostics` may still be non-empty alongside it: the cross-cutting
    /// backends (spell-check, comment removal, ast-grep) run on every routed
    /// file, so a Kotlin file can carry a typo finding while remaining
    /// uncovered by any Kotlin rule. Reporting one does not retract the other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// The engine failure on this file, when there was one.
    ///
    /// Deliberately a separate field from [`LintResult::skipped`]: a skip is poly
    /// correctly declining a file, an error is poly failing on one it accepted,
    /// and a consumer that cannot tell them apart is back to trusting a run that
    /// checked less than it claimed. `diagnostics` beside it are what the other
    /// engines found. Also populated on the synthetic entries the JSON/TOON
    /// renderers append for [`LintRun::errors`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Index into the run's `configs` list: which resolved configuration
    /// governed this file.
    ///
    /// Omitted when it is `0`, which is the run's root config and the answer for
    /// every file outside a monorepo — the same treatment `fixed` gets, and for
    /// the same reason: a field repeated identically on every record is bytes a
    /// reader pays for and learns nothing from.
    #[serde(skip_serializing_if = "is_zero")]
    pub config: usize,
    /// Debug data (cache hit/miss + timing), present only under `--debug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<RunDebug>,
}

impl LintResult {
    /// Whether `--debug` recorded which engines ran on this file, which keeps its record in the
    /// results when there is nothing else to report about it. A skipped file keeps it too: the record
    /// then shows which engines had nothing to check it with.
    #[must_use]
    pub fn has_engine_evidence(&self) -> bool {
        self.debug.as_ref().is_some_and(|debug| !debug.engines.is_empty())
    }

    /// The run-level entry for the engine failure this result carries, when it carries one.
    pub(super) fn engine_error(&self) -> Option<LintError> {
        self.error
            .as_ref()
            .map(|message| LintError::new(self.path.clone(), message.clone()))
    }
}

/// Per-file format outcome.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FormatResult {
    /// File that was formatted.
    pub path: PathBuf,
    /// Whether formatting changed (or would change) the file.
    pub changed: bool,
    /// Why no backend inspected this file, when none did.
    ///
    /// A file routed to a backend that declines it — YAML carrying Go/Helm
    /// template actions, a Jinja template rendering Go — was previously
    /// indistinguishable in the report from one that was checked and found
    /// clean. Carrying the reason lets the summary say so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// The engine failure that stopped this file being formatted, when one did.
    ///
    /// Deliberately a separate field from [`FormatResult::skipped`], for the same
    /// reason [`LintResult::error`] is: a skip is poly correctly declining a file,
    /// an error is poly failing on one it accepted. Without it the format JSON
    /// could not express an errored file at all, so `poly fmt --check --format
    /// json` omitted it entirely and a file poly had failed to read was
    /// indistinguishable from one checked and found clean. Populated on the
    /// synthetic entries the JSON/TOON renderers append for [`FormatRun::errors`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Formatted contents when changed (not serialized).
    #[serde(skip)]
    pub formatted: Option<String>,
    /// Index into the run's `configs` list: which resolved configuration
    /// governed this file.
    ///
    /// Omitted when it is `0`, which is the run's root config and the answer for
    /// every file outside a monorepo — the same treatment `fixed` gets, and for
    /// the same reason: a field repeated identically on every record is bytes a
    /// reader pays for and learns nothing from.
    #[serde(skip_serializing_if = "is_zero")]
    pub config: usize,
    /// Debug data (cache hit/miss + timing), present only under `--debug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<RunDebug>,
}

/// A complete lint run: the per-file results plus the run-level accounting a
/// summary needs to qualify itself.
///
/// [`super::lint`] returns only the results, which cannot express "I checked nothing,
/// because everything was excluded" — the failure mode this type exists to fix.
#[derive(Debug, Clone)]
pub struct LintRun {
    /// Per-file results with diagnostics, applied fixes or requested engine evidence.
    pub results: Vec<LintResult>,
    /// Files whose lint *failed* — an unreadable file, a backend that returned
    /// an error, a bad engine config.
    ///
    /// These used to be logged at `warn` and dropped from the results, so a file
    /// the run had failed to process simply vanished from it and `poly lint`
    /// reported `No issues found.` and exited 0. A backend that errored has not
    /// checked the file, and saying otherwise is a gate that passes without
    /// checking — the same defect [`FormatRun::errors`] exists to prevent.
    ///
    /// Kept apart from [`LintRun::skipped`] on purpose: a skip is poly declining
    /// a file it does not handle, an error is poly failing on a file it took on.
    pub errors: Vec<LintError>,
    /// Files the per-file tier read and applied lint rules to.
    ///
    /// Excludes files whose language nothing in the run has rules for. Those are
    /// read, and the cross-cutting backends do run over them, but counting them
    /// here made `N file(s) linted` include languages poly cannot lint — they
    /// are in [`LintRun::skipped`] instead, with the language named.
    pub checked: usize,
    /// Files the run did not lint, each with its reason — files whose language
    /// no backend has rules for, explicitly named paths no engine covers, and
    /// files every routed backend declined.
    ///
    /// A count alone forced consumers to reconstruct the set from a heuristic
    /// and parse it back out of the human summary, so the names travel with it.
    pub skipped: Vec<SkippedFile>,
    /// Every diagnostic the run found and then dropped, with the mechanism
    /// that dropped it: a rule's own declared path exclusions, a
    /// `[per-file-ignores]` glob, or an in-source `poly: allow[…]` directive.
    ///
    /// None of these is charged to the coverage budget — each is something the
    /// caller asked for — but each has to name itself, or a report is quietly
    /// smaller than what poly found. `results` plus this list is the
    /// unfiltered finding set, reconstructible from **one** run rather than by
    /// re-running poly with the filters off.
    pub suppressed: Vec<SuppressedDiagnostic>,
    /// Native tools that were configured or on by default and absent, each with the files it
    /// should have linted (`shellcheck`). Not skips: see [`DegradedTool`].
    pub degraded: Vec<DegradedTool>,
    /// The configuration each file was governed by, indexed by
    /// [`LintResult::config`] / [`FormatResult::config`].
    ///
    /// A run can span several configs (ADR 0018), and two of them can enforce
    /// different rules while the binary is byte-identical — so a consumer
    /// comparing two clean reports needs this to know whether they are
    /// comparable at all.
    pub configs: Vec<crate::ConfigFingerprint>,
    /// What `[discovery] exclude` / `--exclude` pruned before any of that.
    pub discovery: DiscoveryReport,
    /// The downloadable engine components the run needed: which it used, which it installed, and
    /// which it could not use. Empty for a run that needed none.
    pub components: ComponentsReport,
    /// What [`RunOptions::timings`] collected for this run, or `None` when the
    /// caller did not ask.
    ///
    /// Per run rather than per process, so overlapping runs report only their own
    /// (ADR 0084). The process collector ([`crate::timings::enable`] /
    /// [`crate::timings::take`]) stays for a caller that times phases outside any
    /// run, as the CLI does.
    pub timings: Option<TimingsReport>,
}

/// A complete format run: the per-file results plus what discovery pruned.
#[derive(Debug, Clone)]
pub struct FormatRun {
    /// Per-file results, one per discovered file.
    pub results: Vec<FormatResult>,
    /// Files whose formatter *errored* — an unreadable file, a bad engine
    /// config, or a tool that could not run. A file an engine cannot parse is a
    /// skip, not one of these.
    ///
    /// These used to be logged at `warn` and dropped from the results, so the
    /// run reported `All formatted.` and exited 0 on a file it had failed to
    /// process. A formatter that cannot parse a file has not verified it, and
    /// saying otherwise is a gate that passes without checking. Carried here so
    /// the caller can name the paths and fail.
    pub errors: Vec<FormatError>,
    /// Files the formatter actually inspected.
    ///
    /// The counterpart of [`LintRun::checked`], and computed the same way: a
    /// file every routed backend declined was read but not inspected, so it is
    /// in [`FormatRun::skipped`] rather than in this count. Carried on the run
    /// rather than derived at display time, because the display-time formula
    /// subtracts declines but not *failures* — which would count a file the
    /// formatter could not parse as one it checked.
    pub checked: usize,
    /// Files the run did not inspect, each with its reason — files every routed
    /// backend declined, plus explicitly named paths no engine covers.
    ///
    /// The per-file [`FormatResult::skipped`] already carries the former; this
    /// is the run-level union, so one strict-mode check covers both kinds.
    pub skipped: Vec<SkippedFile>,
    /// Native tools that were configured or on by default and absent, each with the files the
    /// tier-2 reindenter formatted in its place (`rustfmt`, `gofmt`, `shfmt`). Not skips: see
    /// [`DegradedTool`].
    pub degraded: Vec<DegradedTool>,
    /// The configuration each file was governed by, indexed by
    /// [`FormatResult::config`]. The lint side's [`LintRun::configs`], for the
    /// same reason.
    pub configs: Vec<crate::ConfigFingerprint>,
    /// What `[discovery] exclude` / `--exclude` pruned before any of that.
    pub discovery: DiscoveryReport,
    /// The downloadable engine components the run needed: which it used, which it installed, and
    /// which it could not use. Empty for a run that needed none.
    pub components: ComponentsReport,
    /// What [`RunOptions::timings`] collected for this run; see [`LintRun::timings`].
    pub timings: Option<TimingsReport>,
}

/// One file the formatter could not process, and why.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(into = "super::kinds::FormatErrorView")]
#[cfg_attr(feature = "schemars", schemars(with = "super::kinds::FormatErrorView"))]
pub struct FormatError {
    /// File that could not be formatted.
    pub path: PathBuf,
    /// The engine's error, already flattened to a message.
    pub message: String,
}

/// One file the linter could not process, and why.
///
/// The lint counterpart of [`FormatError`], kept as its own type so each side
/// documents the failure in its own terms and neither is silently reshaped by a
/// change to the other.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(into = "super::kinds::LintErrorView")]
#[cfg_attr(feature = "schemars", schemars(with = "super::kinds::LintErrorView"))]
#[non_exhaustive]
pub struct LintError {
    /// File that could not be linted.
    pub path: PathBuf,
    /// The engine's error, already flattened to a message.
    pub message: String,
}

impl LintError {
    /// A failure to lint `path`, with the engine's flattened error `message`.
    pub fn new(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}
