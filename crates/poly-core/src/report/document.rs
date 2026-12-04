//! The machine-readable **document**: what a run found, and what it did not
//! look at.
//!
//! `--format json` used to emit a bare array of per-file records. That answered
//! "what did you find" and left "what did you check" to be reconstructed by
//! walking every record and testing two optional fields — which no consumer
//! did, so a run that skipped everything was indistinguishable from a clean one.
//! Errors were promoted to a top-level list for exactly that reason; this does
//! the same for skips, and adds the count that makes the question answerable in
//! one comparison instead of a scan.
//!
//! The array shape moved to an object to do it. That is a breaking change to
//! `poly lint --format json`, taken deliberately and in one step for both the
//! CLI and the MCP server, so the two cannot answer the same question
//! differently.
//!
//! The document carries a `schema_version` and the producing `poly_version`, and its shape is
//! published as a committed JSON Schema (ADR 0086).

use poly_frontend_api::dto::WorkspaceReport;
use serde::Serialize;

use super::schema::{POLY_VERSION, SCHEMA_VERSION};
use super::verdict::RunVerdict;
use crate::ConfigFingerprint;
use crate::baseline::{BaselineFinding, Comparison};
use crate::components::ComponentsReport;
use crate::discover::DiscoveryReport;
use crate::runner::{
    DegradedTool, FormatError, FormatResult, FormatRun, LintError, LintResult, LintRun, SkippedFile,
    SuppressedDiagnostic,
};
use crate::timings::TimingsReport;

/// What a run actually did, in three numbers.
///
/// **These cannot be derived from `results`, which is why the run states them.**
/// `results` holds only files with something to report, so a file that was
/// checked and found clean appears in no record at all — `checked` counts files
/// that are simply absent from the list. In the other direction a file can be
/// both a result and a skip, since the cross-cutting backends (spell-check,
/// ast-grep, the quality tier) still run over a file whose *language* nothing
/// holds lint rules for, so it can carry findings while not counting as linted.
/// A consumer asking "was everything checked" should compare
/// [`checked`](Self::checked) against the file count it expected.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct RunSummary {
    /// Files the run inspected and had rules for.
    ///
    /// Excludes files whose language nothing in the run lints, which are in
    /// [`skipped`](LintDocument::skipped) with the reason attached.
    pub checked: usize,
    /// Files nothing inspected — the length of the `skipped` list.
    pub skipped: usize,
    /// Files the run **failed** on — the length of the `errors` list. These were
    /// not checked, whatever else the document says.
    pub errored: usize,
    /// Downloadable components the run needed and could not use. Omitted when zero, so a run
    /// that needed none serializes exactly as before.
    #[serde(skip_serializing_if = "is_zero")]
    pub missing_components: usize,
    /// Findings the baseline did not record (`--baseline`). Omitted unless the run was classified
    /// against a baseline, so a run without one serializes exactly as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<usize>,
    /// Findings the baseline records.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<usize>,
    /// Recorded findings this run no longer finds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixed_since_baseline: Option<usize>,
}

impl RunSummary {
    /// A summary of `checked` inspected files, `skipped` skipped, `errored` failed, and
    /// `missing_components` downloadable components the run needed and could not use. The baseline
    /// counts start absent; [`LintDocument::with_baseline`] fills them.
    pub fn new(checked: usize, skipped: usize, errored: usize, missing_components: usize) -> Self {
        Self {
            checked,
            skipped,
            errored,
            missing_components,
            new: None,
            existing: None,
            fixed_since_baseline: None,
        }
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn no_components(report: &ComponentsReport) -> bool {
    report.is_empty()
}

fn no_discovery_notes(report: &DiscoveryReport) -> bool {
    !report.has_notes()
}

/// How a run compared to the baseline it was classified against (`--baseline`, ADR 0108).
///
/// The per-finding classification is on each diagnostic's `baseline` field (`new` or `existing`);
/// this is the run-level account. A configuration or scope mismatch is stated, not treated as an
/// error: the ruleset or the file set moved, so the comparison is flagged rather than refused.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct BaselineReport {
    /// The baseline file, as the caller named it.
    pub file: String,
    /// Findings absent from the baseline.
    pub new: usize,
    /// Findings the baseline records.
    pub existing: usize,
    /// Recorded findings this run covered and no longer finds — the length of
    /// `fixed_since_baseline`.
    pub fixed_since_baseline: usize,
    /// Recorded findings outside this run's scope, or in a file it skipped or failed on, so their
    /// absence is not evidence they were fixed.
    pub outside_scope: usize,
    /// Whether the run's configuration fingerprints equal the baseline's. `false` means the
    /// ruleset moved since the baseline was written.
    pub configs_match: bool,
    /// Whether the run covered the same paths the baseline was written over.
    pub scope_match: bool,
    /// The paths the baseline was written over.
    pub scope: Vec<String>,
}

impl BaselineReport {
    /// The report for a comparison whose baseline file was named `file`.
    #[must_use]
    pub fn of(comparison: &Comparison, file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            new: comparison.new,
            existing: comparison.existing,
            fixed_since_baseline: comparison.fixed_count(),
            outside_scope: comparison.outside_scope_count(),
            configs_match: comparison.configs_match,
            scope_match: comparison.scope_match,
            scope: comparison.baseline_scope.clone(),
        }
    }
}

/// A whole lint run, as a machine consumer sees it.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct LintDocument {
    /// Version of this document's shape. Always present; additive changes keep it, a removed or
    /// retyped field bumps it (ADR 0086). Names the committed schema the document validates
    /// against: `schemas/{kind}-document.v<N>.schema.json`.
    #[cfg_attr(feature = "schemars", schemars(extend("const" = 1)))]
    pub schema_version: u32,
    /// Version of the `poly` build that produced the document. Always present. It differs between
    /// releases for the same input, so a golden test or baseline must mask it.
    pub poly_version: &'static str,
    /// Per-file results, including synthetic entries for files the run failed
    /// on or declined, which carry no diagnostics of their own.
    pub results: Vec<LintResult>,
    /// Files the run **failed** on. Redundant with the `error`-carrying entries
    /// in `results` on purpose: the defect this closes is a consumer reading a
    /// clean-looking list and concluding the files are fine.
    pub errors: Vec<LintError>,
    /// Files nothing inspected, each with the reason. Redundant with the
    /// `skipped`-carrying entries in `results` for the same reason `errors` is.
    pub skipped: Vec<SkippedFile>,
    /// What discovery left out of the walk: excluded files and directories, the paths the caller
    /// named that matched an exclusion, pruned directories and unidentified files — the note the
    /// CLI otherwise prints only to stderr. Omitted when discovery has nothing to say.
    #[serde(skip_serializing_if = "no_discovery_notes")]
    pub discovery: DiscoveryReport,
    /// Diagnostics the run found and then dropped, one entry per finding, each
    /// naming the mechanism responsible.
    ///
    /// The three suppression mechanisms — a rule's own declared path
    /// exclusions, a `[per-file-ignores]` glob, and an in-source
    /// `poly: allow[…]` directive — used to remove findings with nothing
    /// anywhere saying so. None of them is a coverage limitation, so none is
    /// charged to `--deny-skips`; but a caller instruction still has to name
    /// itself. **`results` plus `suppressed` is the unfiltered finding set**,
    /// from a single run.
    ///
    /// Unlike `errors` and `skipped`, this is **omitted when empty**. Those two
    /// are coverage claims a consumer must be able to test unconditionally;
    /// this is additive detail, and omitting it keeps the document a run
    /// suppressed nothing in byte-identical to what consumers already parse.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suppressed: Vec<SuppressedDiagnostic>,
    /// How the run compared to the baseline it was classified against (`--baseline`, ADR 0108):
    /// the file, its scope, the new/existing/fixed counts and whether the run was comparable.
    /// Omitted when no baseline was named.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineReport>,
    /// Recorded findings this run covered and no longer finds. Omitted when no baseline was named
    /// or nothing was fixed, so a run without one serializes exactly as before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixed_since_baseline: Vec<BaselineFinding>,
    /// Native tools that were configured or on by default and not found, each with the files it
    /// should have linted (ADR 0075).
    ///
    /// These files were not skipped — the other engines still ran over them — so they are not in
    /// `skipped` and not charged to `--deny-skips`; see [`DegradedTool`]. Omitted when empty, like
    /// `suppressed`, so a run on a host with every tool serializes exactly as before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<DegradedTool>,
    /// The run's own account of what it covered.
    pub summary: RunSummary,
    /// Whether the run verified what it was asked to, and why not when it did not. `status` is the
    /// outcome the process exit code reports for a run whose exit code depends only on the run.
    pub verdict: RunVerdict,
    /// The configurations that governed this run, indexed by each result's
    /// `config` field.
    ///
    /// Two runs of an identical binary can enforce different rules — a
    /// `poly.toml`, a `poly.local.toml`, a nested config or an `extends` base
    /// can move underneath it — and both report clean. This is what tells a
    /// consumer whether two clean reports are comparable at all. A monorepo run
    /// legitimately carries several entries, each naming the directory it
    /// resolved from, so a difference between sibling packages is attributable
    /// rather than anomalous.
    pub configs: Vec<ConfigFingerprint>,
    /// Downloadable engine components the run needed. Omitted when it needed none.
    #[serde(skip_serializing_if = "no_components")]
    pub components: ComponentsReport,
    /// Where the run's time went, present only when it was asked to collect it
    /// (`RunOptions::timings`, `--timings`). Omitted otherwise, so a document
    /// from a run without it is byte-identical to one from before the key existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timings: Option<TimingsReport>,
    /// The whole-project phase (`cargo clippy`, `cargo-deny`, `workspace = true` hook jobs): each
    /// tool's id, failure flag, reason and ANSI-free output, so the document explains an exit code
    /// a whole-project tool raised. The same type the MCP server's `workspace` result carries.
    ///
    /// Omitted when the phase did not run, so a run without it serializes exactly as before. A
    /// phase withheld from an untrusted repository is present, with no tools and `untrusted` set,
    /// so a withheld phase reads differently from one that never ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whole_project: Option<WorkspaceReport>,
}

impl LintDocument {
    /// Attach the whole-project phase's report (`None` leaves the document as `from_run` built it).
    #[must_use]
    pub fn with_whole_project(mut self, report: Option<WorkspaceReport>) -> Self {
        self.whole_project = report;
        self
    }

    /// Attach the baseline comparison this run was classified by (ADR 0108).
    ///
    /// Sets the `baseline` block, the `fixed_since_baseline` list and the three baseline counts in
    /// `summary`. `verdict` replaces the document's verdict when the caller gated on new findings
    /// only (`--baseline-fail-on new`), so the document states the same outcome the exit code does.
    #[must_use]
    pub fn with_baseline(
        mut self,
        comparison: &Comparison,
        file: impl Into<String>,
        verdict: Option<RunVerdict>,
    ) -> Self {
        let report = BaselineReport::of(comparison, file);
        self.summary.new = Some(report.new);
        self.summary.existing = Some(report.existing);
        self.summary.fixed_since_baseline = Some(report.fixed_since_baseline);
        self.fixed_since_baseline = comparison.fixed.clone();
        self.baseline = Some(report);
        if let Some(verdict) = verdict {
            self.verdict = verdict;
        }
        self
    }

    /// Build the document from a whole run, with no limit on skipped files.
    pub fn from_run(run: &LintRun) -> Self {
        Self::from_run_with_budget(run, None)
    }

    /// Build the document from a whole run whose skips are limited to `budget`
    /// (`--max-skips`), the limit its verdict is judged under.
    pub fn from_run_with_budget(run: &LintRun, budget: Option<usize>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            poly_version: POLY_VERSION,
            results: super::structured::lint_results_for_output(run),
            errors: run.errors.clone(),
            skipped: run.skipped.clone(),
            discovery: run.discovery.clone(),
            suppressed: run.suppressed.clone(),
            baseline: None,
            fixed_since_baseline: Vec::new(),
            degraded: run.degraded.clone(),
            summary: RunSummary::new(
                run.checked,
                run.skipped.len(),
                run.errors.len(),
                run.components.missing.len(),
            ),
            verdict: RunVerdict::of_lint(run, budget),
            configs: run.configs.clone(),
            components: run.components.clone(),
            timings: run.timings.clone(),
            whole_project: None,
        }
    }
}

/// A whole format run, as a machine consumer sees it. The format counterpart of
/// [`LintDocument`], field for field and for the same reasons.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct FormatDocument {
    /// Version of this document's shape. Always present; additive changes keep it, a removed or
    /// retyped field bumps it (ADR 0086). Names the committed schema the document validates
    /// against: `schemas/{kind}-document.v<N>.schema.json`.
    #[cfg_attr(feature = "schemars", schemars(extend("const" = 1)))]
    pub schema_version: u32,
    /// Version of the `poly` build that produced the document. Always present. It differs between
    /// releases for the same input, so a golden test or baseline must mask it.
    pub poly_version: &'static str,
    /// Per-file results, including synthetic entries for failed and declined
    /// files.
    pub results: Vec<FormatResult>,
    /// Files the run failed on.
    pub errors: Vec<FormatError>,
    /// Files nothing inspected, each with the reason.
    pub skipped: Vec<SkippedFile>,
    /// Native tools that were configured or on by default and not found, each with the files the
    /// tier-2 reindenter formatted in its place (ADR 0075). Not skips; omitted when empty. See
    /// [`LintDocument::degraded`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<DegradedTool>,
    /// What discovery left out of the walk: excluded files and directories, the paths the caller
    /// named that matched an exclusion, pruned directories and unidentified files — the note the
    /// CLI otherwise prints only to stderr. Omitted when discovery has nothing to say.
    #[serde(skip_serializing_if = "no_discovery_notes")]
    pub discovery: DiscoveryReport,
    /// The run's own account of what it covered.
    pub summary: RunSummary,
    /// Whether the run verified what it was asked to, and why not when it did not. `status` is the
    /// outcome the process exit code reports for a run whose exit code depends only on the run.
    pub verdict: RunVerdict,
    /// The configurations that governed this run, indexed by each result's
    /// `config` field.
    ///
    /// Two runs of an identical binary can enforce different rules — a
    /// `poly.toml`, a `poly.local.toml`, a nested config or an `extends` base
    /// can move underneath it — and both report clean. This is what tells a
    /// consumer whether two clean reports are comparable at all. A monorepo run
    /// legitimately carries several entries, each naming the directory it
    /// resolved from, so a difference between sibling packages is attributable
    /// rather than anomalous.
    pub configs: Vec<ConfigFingerprint>,
    /// Downloadable engine components the run needed. Omitted when it needed none.
    #[serde(skip_serializing_if = "no_components")]
    pub components: ComponentsReport,
    /// Where the run's time went; see [`LintDocument::timings`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timings: Option<TimingsReport>,
}

impl FormatDocument {
    /// Build the document from a whole run, with no limit on skipped files.
    pub fn from_run(run: &FormatRun) -> Self {
        Self::from_run_with_budget(run, None)
    }

    /// Build the document from a whole run whose skips are limited to `budget`
    /// (`--max-skips`), the limit its verdict is judged under.
    pub fn from_run_with_budget(run: &FormatRun, budget: Option<usize>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            poly_version: POLY_VERSION,
            results: super::structured::format_results_for_output(run),
            errors: run.errors.clone(),
            skipped: run.skipped.clone(),
            degraded: run.degraded.clone(),
            discovery: run.discovery.clone(),
            summary: RunSummary::new(
                run.checked,
                run.skipped.len(),
                run.errors.len(),
                run.components.missing.len(),
            ),
            verdict: RunVerdict::of_format(run, budget),
            configs: run.configs.clone(),
            components: run.components.clone(),
            timings: run.timings.clone(),
        }
    }
}
