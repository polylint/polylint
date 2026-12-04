use std::path::PathBuf;

use poly_config::RunContext;
use poly_config::run_control::{RunControl, Stopped};
use poly_config::trust::TrustMode;
use poly_core::SkippedFile;
use poly_core::{Diagnostic, LintResult};
use poly_engine_api::engine::BaselineState;
use poly_frontend_api::wire::InstallMode;

use super::*;

fn skip(path: &str, reason: &str) -> SkippedFile {
    SkippedFile::new(PathBuf::from(path), reason.to_owned())
}

#[test]
fn the_wrapper_keeps_the_document_verdicts_reason_text_and_exit_code() {
    let verdict = Verdict::from(RunVerdict {
        status: VerdictStatus::NotVerified,
        findings: true,
        reasons: vec![poly_core::report::VerdictReason {
            kind: poly_core::report::VerdictReasonKind::RunErrors,
            detail: "the run failed on 2 files".to_owned(),
            count: Some(2),
        }],
    });
    assert_eq!(
        verdict,
        Verdict::NotVerified(vec!["the run failed on 2 files".to_owned()])
    );
    assert_eq!(verdict.exit_code(), 2);
    assert!(verdict.is_error());
    assert_eq!(
        Verdict::from(RunVerdict {
            status: VerdictStatus::Findings,
            findings: true,
            reasons: Vec::new()
        })
        .exit_code(),
        1
    );
    assert!(!Verdict::Clean.is_error());
}

#[test]
fn the_skip_budget_charges_only_unannounced_skips() {
    let skipped = [
        skip("a.csproj", "no matching engine for this file type"),
        skip("b.py", poly_core::runner::FILTERED_SKIP),
    ];
    assert!(over_budget(&skipped, None).is_empty(), "no budget, no charge");
    assert!(
        over_budget(&skipped, Some(1)).is_empty(),
        "one charged skip fits a budget of one"
    );
    let charged = over_budget(&skipped, Some(0));
    assert_eq!(charged.len(), 1, "{charged:?}");
    assert_eq!(charged[0].path, PathBuf::from("a.csproj"));
}

#[test]
fn the_request_maps_onto_the_run_options() {
    let config = Config {
        force_exclude: true,
        ..Config::default()
    };
    let request = RunRequest {
        exclude: vec!["gen/**".to_owned()],
        only: vec!["ruff".to_owned()],
        include_excluded: true,
        no_cache: true,
        jobs: Some(3),
        fix_generated: true,
        show_suppressed: true,
        config: Some("poly.toml".to_owned()),
        install: InstallMode::Never,
        ..RunRequest::default()
    };
    let options = run_options(&request, &config, None);
    assert_eq!(options.exclude, ["gen/**"]);
    assert_eq!(options.only, ["ruff"]);
    assert!(
        !options.force_exclude,
        "include_excluded beats [discovery] force_exclude"
    );
    assert!(options.no_cache && options.fix_generated && options.explicit_config && options.show_suppressed);
    assert_eq!(options.jobs, Some(3));
    assert_eq!(
        options.on_missing,
        Some(poly_config::v2::OnMissing::Skip),
        "install: never implies skip"
    );
    let explicit = RunRequest {
        on_missing: Some(OnMissingMode::Fail),
        ..request
    };
    assert_eq!(
        run_options(&explicit, &config, None).on_missing,
        Some(poly_config::v2::OnMissing::Fail),
        "an explicit on_missing wins over the one install implies"
    );
    assert!(run_options(&RunRequest::default(), &config, None).force_exclude);
}

#[test]
fn process_isolation_never_replaces_the_callers_context() {
    // Regression (ADR 0111): `run_options` used to build a synthetic `RunContext::from_process()`
    // for a non-default isolation, which then displaced the caller's pinned context in `prepare`.
    // Every run that opted into isolation lost its stop handle (ADR 0100), its component host and
    // index (ADR 0106), its rule-pack source, worker budget, trust and offline state.
    let config = Config {
        components: poly_config::v2::ComponentsConfig {
            isolation: poly_config::v2::Isolation::Process,
            sidecar_restarts: 2,
            ..poly_config::v2::ComponentsConfig::default()
        },
        ..Config::default()
    };
    assert!(
        run_options(&RunRequest::default(), &config, None).context.is_none(),
        "the isolation setting belongs to the pre-plan pass, not to a synthesized context"
    );

    // The composition `prepare` performs: the caller's pinned context is the one the run gets.
    let control = RunControl::default();
    let pinned = Arc::new(
        RunContext::builder(TrustMode::Unenforced)
            .control(control.clone())
            .build(),
    );
    let _entered = pinned.enter();
    let mut options = run_options(&RunRequest::default(), &config, None);
    options.context = options.context.take().or_else(RunContext::current);
    let context = options.context.expect("the pinned context reaches the run");
    assert!(Arc::ptr_eq(&context, &pinned));
    // And it can still stop an isolation-enabled run.
    control.cancel();
    assert_eq!(context.control().check(), Err(Stopped::Cancelled));
}

#[test]
fn only_and_skip_together_are_refused() {
    let request = RunRequest {
        only: vec!["ruff".to_owned()],
        skip: vec!["typos".to_owned()],
        ..RunRequest::default()
    };
    assert!(validate(&request).is_err());
    assert!(validate(&RunRequest::default()).is_ok());
}

fn gate(fail_on: Severity, max_warnings: Option<usize>) -> Gate {
    Gate { fail_on, max_warnings }
}

#[test]
fn the_default_gate_fails_on_errors_alone() {
    let default = Gate::default();
    assert!(!default.is_crossed([Severity::Warning, Severity::Info, Severity::Hint]));
    assert!(default.is_crossed([Severity::Warning, Severity::Error]));
    assert!(default.widened_reasons([Severity::Error, Severity::Warning]).is_empty());
}

/// `(fail_on, severities, crossed)`: a finding at or above `fail_on` crosses; a hint never
/// does, since `--fail-on` stops at info.
#[test]
fn fail_on_gates_every_severity_at_or_above_it() {
    let cases = [
        (Severity::Warning, vec![Severity::Info, Severity::Hint], false),
        (Severity::Warning, vec![Severity::Warning], true),
        (Severity::Warning, vec![Severity::Error], true),
        (Severity::Info, vec![Severity::Hint], false),
        (Severity::Info, vec![Severity::Info], true),
        (Severity::Info, vec![Severity::Warning], true),
    ];
    for (fail_on, severities, crossed) in cases {
        assert_eq!(
            gate(fail_on, None).is_crossed(severities.clone()),
            crossed,
            "{fail_on:?} {severities:?}"
        );
    }
}

#[test]
fn max_warnings_counts_only_warnings_and_fails_strictly_above_the_limit() {
    let warnings = |count: usize| vec![Severity::Warning; count];
    let gate = gate(Severity::Error, Some(3));
    assert!(!gate.is_crossed(warnings(3)));
    assert!(gate.is_crossed(warnings(4)));
    assert!(!gate.is_crossed([warnings(3), vec![Severity::Info; 5]].concat()));
}

#[test]
fn the_reasons_name_each_crossed_gate_with_its_count() {
    let severities = [Severity::Warning, Severity::Warning, Severity::Info];
    assert_eq!(
        gate(Severity::Warning, Some(1)).widened_reasons(severities),
        [
            "2 findings at or above warning (--fail-on warning)",
            "2 warnings exceed --max-warnings 1"
        ]
    );
    assert_eq!(
        gate(Severity::Info, None).widened_reasons([Severity::Info]),
        ["1 finding at or above info (--fail-on info)"]
    );
}

/// A one-file run holding `diagnostics`.
fn lint_run(diagnostics: Vec<Diagnostic>) -> LintRun {
    LintRun {
        results: vec![LintResult {
            path: PathBuf::from("a.py"),
            diagnostics,
            suppressed: Vec::new(),
            fix_withheld_generated: false,
            fixed: 0,
            skipped: None,
            error: None,
            config: 0,
            debug: None,
        }],
        errors: Vec::new(),
        checked: 1,
        skipped: Vec::new(),
        suppressed: Vec::new(),
        degraded: Vec::new(),
        configs: Vec::new(),
        discovery: Default::default(),
        components: Default::default(),
        timings: None,
    }
}

#[test]
fn a_new_warning_the_gate_fails_is_findings_in_the_document_too() {
    let run = lint_run(vec![Diagnostic::new("typos", Severity::Warning, "a typo")]);
    let warning_gate = gate(Severity::Warning, None);

    assert_eq!(
        Verdict::of_lint_new_only(&run, None, &warning_gate),
        Verdict::Findings,
        "the exit code counts a new warning past --fail-on warning"
    );
    let document = Verdict::document_of_lint_new_only(&run, None, &warning_gate);
    assert_eq!(
        document.status,
        VerdictStatus::Findings,
        "a document must not read clean for a run that exits 1"
    );
    assert!(document.findings);
}

#[test]
fn an_existing_warning_alone_leaves_the_document_clean() {
    let mut existing = Diagnostic::new("typos", Severity::Warning, "a known typo");
    existing.baseline = Some(BaselineState::Existing);
    let run = lint_run(vec![existing]);
    let warning_gate = gate(Severity::Warning, None);

    assert_eq!(
        Verdict::of_lint_new_only(&run, None, &warning_gate),
        Verdict::Clean,
        "the baseline excuses the finding the run already recorded"
    );
    let document = Verdict::document_of_lint_new_only(&run, None, &warning_gate);
    assert_eq!(document.status, VerdictStatus::Clean);
    assert!(!document.findings);
}
