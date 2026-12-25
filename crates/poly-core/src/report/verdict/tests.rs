use std::path::PathBuf;

use super::*;
use crate::components::MissingComponent;

fn skip(path: &str, reason: &str) -> SkippedFile {
    SkippedFile {
        path: PathBuf::from(path),
        reason: reason.to_owned(),
    }
}

fn components(blocking: &[bool]) -> ComponentsReport {
    ComponentsReport {
        missing: blocking
            .iter()
            .map(|&blocking| MissingComponent {
                name: "python".to_owned(),
                kind: "offline".to_owned(),
                reason: "component not installed: python (offline)".to_owned(),
                blocking,
            })
            .collect(),
        ..ComponentsReport::default()
    }
}

/// `(name, errors, blocking components, skips, budget, findings, status, reason kinds)`.
type Case<'a> = (
    &'a str,
    usize,
    &'a [bool],
    &'a [SkippedFile],
    Option<usize>,
    bool,
    VerdictStatus,
    Vec<VerdictReasonKind>,
);

#[test]
// poly: allow[function-too-long] table-driven test; the length is the case table
fn every_run_condition_maps_to_one_status_and_one_exit_code() {
    use VerdictReasonKind::{ComponentMissing, RunErrors, SkipsOverBudget};
    use VerdictStatus::{Clean, Findings, NotVerified};
    let uncovered = [skip("a.csproj", NO_ENGINE_REASON)];
    let instructed = [skip("b.py", crate::FILTERED_SKIP)];
    let cases: Vec<Case<'_>> = vec![
        ("clean", 0, &[], &[], Some(0), false, Clean, vec![]),
        ("findings", 0, &[], &[], Some(0), true, Findings, vec![]),
        (
            "an error in a file",
            1,
            &[],
            &[],
            None,
            false,
            NotVerified,
            vec![RunErrors],
        ),
        (
            "a blocking component",
            0,
            &[true],
            &[],
            None,
            false,
            NotVerified,
            vec![ComponentMissing],
        ),
        ("a skipped component", 0, &[false], &[], None, false, Clean, vec![]),
        (
            "skips over budget",
            0,
            &[],
            &uncovered,
            Some(0),
            false,
            NotVerified,
            vec![SkipsOverBudget],
        ),
        ("skips without a budget", 0, &[], &uncovered, None, false, Clean, vec![]),
        (
            "an instructed skip is free",
            0,
            &[],
            &instructed,
            Some(0),
            false,
            Clean,
            vec![],
        ),
        (
            "errors beat findings",
            1,
            &[],
            &[],
            None,
            true,
            NotVerified,
            vec![RunErrors],
        ),
        (
            "every cause is named",
            2,
            &[true],
            &uncovered,
            Some(0),
            true,
            NotVerified,
            vec![RunErrors, ComponentMissing, SkipsOverBudget],
        ),
    ];
    for (name, errors, blocking, skipped, budget, findings, status, kinds) in cases {
        let verdict = RunVerdict::classify(errors, &components(blocking), skipped, budget, findings);
        let got: Vec<_> = verdict.reasons.iter().map(|reason| reason.kind).collect();
        assert_eq!(verdict.status, status, "{name}: {verdict:?}");
        assert_eq!(got, kinds, "{name}");
        assert_eq!(
            verdict.findings, findings,
            "{name}: findings survive a not-verified status"
        );
    }
}

#[test]
fn exit_codes_follow_the_status() {
    assert_eq!(VerdictStatus::Clean.exit_code(), 0);
    assert_eq!(VerdictStatus::Findings.exit_code(), 1);
    assert_eq!(VerdictStatus::NotVerified.exit_code(), 2);
}

#[test]
fn the_reasons_keep_the_prose_the_cli_prints_and_their_counts() {
    let skipped = [skip("a.csproj", NO_ENGINE_REASON), skip("b.csproj", NO_ENGINE_REASON)];
    let verdict = RunVerdict::classify(2, &components(&[true, true]), &skipped, Some(1), false);
    let details: Vec<_> = verdict.reasons.iter().map(|r| (r.detail.as_str(), r.count)).collect();
    assert_eq!(
        details,
        [
            ("the run failed on 2 files", Some(2)),
            ("a needed component is not installed", Some(2)),
            ("2 files skipped (limit 1)", Some(2)),
        ]
    );
}

#[test]
fn serializes_the_status_and_kinds_as_snake_case_and_omits_an_absent_count() {
    let verdict = RunVerdict {
        status: VerdictStatus::NotVerified,
        findings: true,
        reasons: vec![
            VerdictReason {
                kind: VerdictReasonKind::SkipsOverBudget,
                detail: "1 file skipped (limit 0)".to_owned(),
                count: Some(1),
            },
            VerdictReason {
                kind: VerdictReasonKind::WorkspaceToolFailed,
                detail: "a tool failed".to_owned(),
                count: None,
            },
        ],
    };
    assert_eq!(
        serde_json::to_value(&verdict).unwrap(),
        serde_json::json!({
            "status": "not_verified",
            "findings": true,
            "reasons": [
                {"kind": "skips_over_budget", "detail": "1 file skipped (limit 0)", "count": 1},
                {"kind": "workspace_tool_failed", "detail": "a tool failed"},
            ],
        })
    );
}

#[test]
fn the_budget_charges_only_unannounced_skips() {
    let skipped = [skip("a.csproj", NO_ENGINE_REASON), skip("b.py", crate::FILTERED_SKIP)];
    assert!(over_budget(&skipped, None).is_empty(), "no budget, no charge");
    assert!(
        over_budget(&skipped, Some(1)).is_empty(),
        "one charged skip fits a budget of one"
    );
    let charged = over_budget(&skipped, Some(0));
    assert_eq!(charged.len(), 1, "{charged:?}");
    assert_eq!(charged[0].path, PathBuf::from("a.csproj"));
}

const NO_ENGINE_REASON: &str = crate::NO_ENGINE_SKIP;
