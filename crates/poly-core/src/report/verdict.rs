//! The run's **verdict**: whether it verified what it was asked to, stated in the document
//! (ADR 0089).
//!
//! The CLI maps the verdict to its exit code (0 clean, 1 findings, 2 not verified) and the MCP
//! server to `isError`. Both used to compute it from the run privately, and a consumer of the JSON
//! had to reproduce that logic and parse prose to learn why a run was "not verified". The document
//! now carries it, so a consumer reads the outcome instead of rederiving it.
//!
//! The document does not carry an exit code. The exit code also depends on things a document
//! cannot contain (a whole-project tool failing after the document is written, a serialization
//! failure, `--fail-on`), so the document states the verdict and the CLI maps it.

use serde::Serialize;

use super::layout::files;
use crate::Severity;
use crate::components::ComponentsReport;
use crate::runner::{FormatRun, LintRun, SkippedFile, is_withdrawal_reason};
use poly_engine_api::engine::BaselineState;

/// The outcome a run reports. It is the outcome the exit code reports for a run whose exit code
/// depends only on the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VerdictStatus {
    /// Everything named was checked and nothing needs attention.
    Clean,
    /// Everything named was checked; there are error-severity findings, or formatting drift.
    Findings,
    /// The run did not check everything it was asked to; the reasons say why.
    NotVerified,
}

impl VerdictStatus {
    /// The CLI exit code of this outcome: 0 clean, 1 findings, 2 not verified.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Clean => 0,
            Self::Findings => 1,
            Self::NotVerified => 2,
        }
    }
}

/// Why a run is [`VerdictStatus::NotVerified`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VerdictReasonKind {
    /// The run failed on some files; each is in `errors`.
    RunErrors,
    /// A needed component is not installed and `[components] on_missing = "fail"`.
    ComponentMissing,
    /// More files were skipped than `--deny-skips` / `--max-skips` allows.
    SkipsOverBudget,
    /// A whole-project tool failed. A document is written before that phase finishes, so poly
    /// states it through the exit code and stderr; the value is reserved for consumers that fold
    /// the phase's outcome into a verdict of their own.
    WorkspaceToolFailed,
}

/// One cause of a [`VerdictStatus::NotVerified`] outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VerdictReason {
    /// The machine-readable cause.
    pub kind: VerdictReasonKind,
    /// The same cause in words, as the CLI prints it.
    pub detail: String,
    /// How many files or components the cause covers, when it counts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

/// The verdict of a finished run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RunVerdict {
    /// The outcome the exit code reports.
    pub status: VerdictStatus,
    /// Whether the run found anything that needs attention: an error-severity finding on the lint
    /// side, formatting drift on the format side. True even when `status` is `not_verified`, so a
    /// run with errors in some files and findings in others reports both.
    pub findings: bool,
    /// Why the run is not verified; empty otherwise.
    pub reasons: Vec<VerdictReason>,
}

impl RunVerdict {
    /// The verdict on a lint run under a skip `budget` (`--max-skips`).
    #[must_use]
    pub fn of_lint(run: &LintRun, budget: Option<usize>) -> Self {
        let error_findings = run
            .results
            .iter()
            .any(|result| result.diagnostics.iter().any(|d| d.severity == Severity::Error));
        Self::classify(run.errors.len(), &run.components, &run.skipped, budget, error_findings)
    }

    /// The verdict on a lint run gated on findings absent from its baseline (`--baseline-fail-on
    /// new`, ADR 0108): an error-severity finding the baseline records does not make the run
    /// `findings`. The reasons for a `not_verified` run are unchanged — a baseline never excuses a
    /// skip, a failed file or a missing component.
    #[must_use]
    pub fn of_lint_new_only(run: &LintRun, budget: Option<usize>) -> Self {
        let error_findings = run.results.iter().any(|result| {
            result
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error && d.baseline != Some(BaselineState::Existing))
        });
        Self::classify(run.errors.len(), &run.components, &run.skipped, budget, error_findings)
    }

    /// The verdict on a format run under a skip `budget`: drift is the finding.
    #[must_use]
    pub fn of_format(run: &FormatRun, budget: Option<usize>) -> Self {
        let drift = run.results.iter().any(|result| result.changed);
        Self::classify(run.errors.len(), &run.components, &run.skipped, budget, drift)
    }

    fn classify(
        errors: usize,
        components: &ComponentsReport,
        skipped: &[SkippedFile],
        budget: Option<usize>,
        findings: bool,
    ) -> Self {
        let over_budget = over_budget(skipped, budget);
        let mut reasons = Vec::new();
        if errors > 0 {
            reasons.push(VerdictReason {
                kind: VerdictReasonKind::RunErrors,
                detail: format!("the run failed on {}", files(errors)),
                count: Some(errors),
            });
        }
        let blocking = components.missing.iter().filter(|missing| missing.blocking).count();
        if blocking > 0 {
            reasons.push(VerdictReason {
                kind: VerdictReasonKind::ComponentMissing,
                detail: "a needed component is not installed".to_owned(),
                count: Some(blocking),
            });
        }
        if !over_budget.is_empty() {
            reasons.push(VerdictReason {
                kind: VerdictReasonKind::SkipsOverBudget,
                detail: format!(
                    "{} skipped (limit {})",
                    files(over_budget.len()),
                    budget.unwrap_or_default()
                ),
                count: Some(over_budget.len()),
            });
        }
        let status = match (reasons.is_empty(), findings) {
            (false, _) => VerdictStatus::NotVerified,
            (true, true) => VerdictStatus::Findings,
            (true, false) => VerdictStatus::Clean,
        };
        Self {
            status,
            findings,
            reasons,
        }
    }
}

/// The skipped files that put a run over `budget` (`max_skips`), or nothing when it stays
/// within it or names no budget.
///
/// A file left unchecked by an instruction the caller wrote — `only` / `skip`, or
/// `enabled = false` — is not charged. The budget catches coverage the run lost *without saying
/// so*, and an instruction that names itself in the report is the opposite of that.
#[must_use]
pub fn over_budget(skipped: &[SkippedFile], budget: Option<usize>) -> Vec<&SkippedFile> {
    let Some(budget) = budget else {
        return Vec::new();
    };
    let charged: Vec<&SkippedFile> = skipped
        .iter()
        .filter(|entry| !is_withdrawal_reason(&entry.reason))
        .collect();
    if charged.len() <= budget {
        return Vec::new();
    }
    charged
}

#[cfg(test)]
mod tests;
