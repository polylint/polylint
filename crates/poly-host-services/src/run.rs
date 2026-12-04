//! The run request both surfaces build a lint or format run from, and the verdict both read
//! back from it.
//!
//! The CLI and the MCP server used to assemble [`RunOptions`] separately, and a flag added to
//! one never reached the other (`force_exclude` was once hard-coded on the MCP side). Both now
//! fill one [`RunRequest`] and call [`run_options`], so a new run option is one field here; the
//! `mcp_flag_coverage` test in `poly-cli` fails until a new CLI flag is mapped or excluded with a
//! reason. [`Verdict`] is the one classifier of a finished run: the CLI maps it to its exit code,
//! the MCP server to `isError`.

use std::path::PathBuf;
use std::sync::Arc;

use poly_config::v2::ComponentIsolation;
use poly_config::{BaseConfigResolver, RunContext};
use poly_core::report::{RunVerdict, VerdictStatus};
use poly_core::{Config, FormatRun, LintRun, RunOptions, Severity};
use poly_engine_api::engine::BaselineState;
use poly_frontend_api::wire::{OnMissingMode, RunRequest};

use crate::ops::install_policy;

/// The paths a request names, as the run receives them: the current directory when it names
/// none, matching the CLI default.
#[must_use]
pub fn request_paths(paths: &[String]) -> Vec<PathBuf> {
    if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths.iter().map(PathBuf::from).collect()
    }
}

/// The [`RunOptions`] a request stands for under `config`.
///
/// `resolver` resolves the `extends` bases of the nested configs the run discovers; the caller
/// passes the one it loaded `config` with. `force_exclude` follows the CLI's precedence:
/// `include_excluded` beats `[discovery] force_exclude`, whose built-in default is on. An
/// explicit `on_missing` beats the one `install: never` implies.
#[must_use]
pub fn run_options(request: &RunRequest, config: &Config, resolver: Option<Arc<dyn BaseConfigResolver>>) -> RunOptions {
    let (install, implied_on_missing) = install_policy(request.install);
    RunOptions {
        no_cache: request.no_cache,
        jobs: request.jobs,
        exclude: request.exclude.clone(),
        force_exclude: !request.include_excluded && config.force_exclude,
        fix_generated: request.fix_generated,
        show_suppressed: request.show_suppressed,
        unsafe_fixes: request.unsafe_fixes,
        generated: None,
        explicit_config: request.config.is_some(),
        config_resolver: resolver,
        only: request.only.clone(),
        skip: request.skip.clone(),
        on_missing: request.on_missing.map(on_missing).or(implied_on_missing),
        install,
        context: isolation_context(config),
        ..RunOptions::default()
    }
}

/// A run context carrying `[components] isolation` when it changes the default.
///
/// `None` keeps the CLI's one-context-free process exactly as it was. Opting into process
/// isolation builds a context from the process state (trust, offline, `--set`, worker budget) so
/// the run reads the same policy it always did, and the pre-plan pass uses the isolation setting
/// for the host it builds (ADR 0111).
fn isolation_context(config: &Config) -> Option<Arc<RunContext>> {
    let isolation = ComponentIsolation::of(&config.components);
    (!isolation.is_default()).then(|| Arc::new(RunContext::from_process().with_component_isolation(isolation)))
}

/// The `[components] on_missing` value a request's `on_missing` stands for.
#[must_use]
pub fn on_missing(mode: OnMissingMode) -> poly_config::v2::OnMissing {
    match mode {
        OnMissingMode::Fail => poly_config::v2::OnMissing::Fail,
        OnMissingMode::Skip => poly_config::v2::OnMissing::Skip,
    }
}

/// Refuse a request the CLI's argument parser would have refused.
///
/// # Errors
///
/// When `only` and `skip` are both set: one narrows to a set, the other removes from it, and
/// the CLI makes them mutually exclusive.
pub fn validate(request: &RunRequest) -> anyhow::Result<()> {
    anyhow::ensure!(
        request.only.is_empty() || request.skip.is_empty(),
        "`only` and `skip` cannot be combined"
    );
    Ok(())
}

pub use poly_core::report::over_budget;

/// The severity gate on a lint run: which findings turn a verified run into exit 1.
///
/// The default is today's behaviour, error-severity findings only. `fail_on` widens the set to
/// every finding at or above a severity; `max_warnings` independently fails a run holding more
/// than that many warnings. Neither can change a run that did not verify (exit 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gate {
    /// A finding at or above this severity fails the run.
    pub fail_on: Severity,
    /// More than this many warning-severity findings fail the run.
    pub max_warnings: Option<usize>,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            fail_on: Severity::Error,
            max_warnings: None,
        }
    }
}

/// How serious a severity is: lower is more serious.
const fn rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    }
}

impl Gate {
    /// Whether `severities` cross the gate.
    #[must_use]
    pub fn is_crossed(&self, severities: impl IntoIterator<Item = Severity>) -> bool {
        let counts = Counts::of(self, severities);
        counts.gated > 0 || self.over_warnings(&counts)
    }

    /// The reasons beyond error-severity findings that `severities` cross the gate, for the
    /// stderr line naming them: errors are already in the report, so the default gate says
    /// nothing.
    #[must_use]
    pub fn widened_reasons(&self, severities: impl IntoIterator<Item = Severity>) -> Vec<String> {
        let counts = Counts::of(self, severities);
        let mut reasons = Vec::new();
        if self.fail_on != Severity::Error && counts.gated > 0 {
            let name = severity_name(self.fail_on);
            reasons.push(format!(
                "{} at or above {name} (--fail-on {name})",
                poly_core::report::quantity(counts.gated, "finding", "findings")
            ));
        }
        if let Some(limit) = self.max_warnings.filter(|_| self.over_warnings(&counts)) {
            reasons.push(format!(
                "{} exceed --max-warnings {limit}",
                poly_core::report::quantity(counts.warnings, "warning", "warnings")
            ));
        }
        reasons
    }

    fn over_warnings(&self, counts: &Counts) -> bool {
        self.max_warnings.is_some_and(|limit| counts.warnings > limit)
    }
}

/// What a gate counts in a run's findings.
struct Counts {
    /// Findings at or above the gate's `fail_on`.
    gated: usize,
    /// Warning-severity findings.
    warnings: usize,
}

impl Counts {
    fn of(gate: &Gate, severities: impl IntoIterator<Item = Severity>) -> Self {
        severities
            .into_iter()
            .fold(Self { gated: 0, warnings: 0 }, |counts, severity| Self {
                gated: counts.gated + usize::from(rank(severity) <= rank(gate.fail_on)),
                warnings: counts.warnings + usize::from(severity == Severity::Warning),
            })
    }
}

const fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "hint",
    }
}

/// What a finished run proved: the document's [`RunVerdict`] without its machine detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Everything named was checked and nothing needs attention.
    Clean,
    /// Everything named was checked; a lint finding crossed the severity gate (error by default), or formatting drift.
    Findings,
    /// The run did not check everything it was asked to; each entry says why.
    NotVerified(Vec<String>),
}

impl Verdict {
    /// The verdict on a lint run under a skip `budget` and a severity `gate`.
    #[must_use]
    pub fn of_lint(run: &LintRun, budget: Option<usize>, gate: &Gate) -> Self {
        Self::lint_under(run, budget, gate, false)
    }

    /// [`of_lint`](Self::of_lint) gated on the findings **absent from the run's baseline**
    /// (`--baseline-fail-on new`, ADR 0108): an existing finding still crosses the severity gate
    /// for reporting, but does not fail the run. A run that did not verify keeps priority, since a
    /// baseline never excuses a skip, a failed file or a missing component.
    #[must_use]
    pub fn of_lint_new_only(run: &LintRun, budget: Option<usize>, gate: &Gate) -> Self {
        Self::lint_under(run, budget, gate, true)
    }

    /// The document's verdict for a run gated on new findings
    /// ([`of_lint_new_only`](Self::of_lint_new_only)), with the same gate applied, so a machine
    /// consumer never reads `clean` from a run the exit code failed with findings.
    ///
    /// [`RunVerdict::of_lint_new_only`] counts only error-severity findings; a new warning past
    /// `--fail-on warning` or `--max-warnings N` would otherwise leave the document `clean` while
    /// the process exits 1.
    #[must_use]
    pub fn document_of_lint_new_only(run: &LintRun, budget: Option<usize>, gate: &Gate) -> RunVerdict {
        let mut document = RunVerdict::of_lint_new_only(run, budget);
        if document.status == VerdictStatus::Clean
            && matches!(Self::of_lint_new_only(run, budget, gate), Self::Findings)
        {
            document.status = VerdictStatus::Findings;
            document.findings = true;
        }
        document
    }

    fn lint_under(run: &LintRun, budget: Option<usize>, gate: &Gate, new_only: bool) -> Self {
        // The document's verdict for this run; a widened gate only ever turns a clean run into
        // findings. A run that did not verify keeps priority, whatever the gate says.
        let document = if new_only {
            RunVerdict::of_lint_new_only(run, budget)
        } else {
            RunVerdict::of_lint(run, budget)
        };
        let verdict: Self = document.into();
        if verdict != Self::Clean {
            return verdict;
        }
        let severities = run.results.iter().flat_map(|result| {
            result
                .diagnostics
                .iter()
                .filter(move |diagnostic| !new_only || diagnostic.baseline != Some(BaselineState::Existing))
                .map(|diagnostic| diagnostic.severity)
        });
        if gate.is_crossed(severities) {
            Self::Findings
        } else {
            Self::Clean
        }
    }

    /// The verdict on a format run under a skip `budget`: drift is the finding.
    #[must_use]
    pub fn of_format(run: &FormatRun, budget: Option<usize>) -> Self {
        RunVerdict::of_format(run, budget).into()
    }

    /// The CLI exit code: 0 clean, 1 findings, 2 not verified.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Clean => VerdictStatus::Clean,
            Self::Findings => VerdictStatus::Findings,
            Self::NotVerified(_) => VerdictStatus::NotVerified,
        }
        .exit_code()
    }

    /// The MCP `isError` flag: only a run that did not verify is a tool error. Findings are the
    /// result a caller asked for, not a failure of the call.
    #[must_use]
    pub fn is_error(&self) -> bool {
        matches!(self, Self::NotVerified(_))
    }
}

impl From<RunVerdict> for Verdict {
    fn from(verdict: RunVerdict) -> Self {
        match verdict.status {
            VerdictStatus::NotVerified => Self::NotVerified(verdict.reasons.into_iter().map(|r| r.detail).collect()),
            VerdictStatus::Findings => Self::Findings,
            VerdictStatus::Clean => Self::Clean,
        }
    }
}

#[cfg(test)]
mod tests;
