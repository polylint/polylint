//! What a recorded finding's absence proves: the run must have covered its file, and its path must
//! really be inside the run's scope.

use std::path::PathBuf;

use super::*;
use crate::discover::DiscoveryReport;
use crate::runner::LintRun;

/// A baseline recording one finding per `(path, fingerprint)` pair, over the whole tree.
fn baseline_over(findings: &[(&str, &str)]) -> Baseline {
    Baseline {
        configs: Vec::new(),
        findings: findings
            .iter()
            .map(|(path, fingerprint)| BaselineFinding {
                fingerprint: (*fingerprint).to_owned(),
                path: (*path).to_owned(),
                rule_id: "typos/typo".to_owned(),
                severity: Severity::Warning,
                title: "a finding".to_owned(),
            })
            .collect(),
        poly_version: "test".to_owned(),
        schema_version: BASELINE_SCHEMA_VERSION,
        scope: vec![".".to_owned()],
    }
}

/// A run that found nothing, over the discovery report `discovery`.
fn run_with(discovery: DiscoveryReport) -> LintRun {
    LintRun {
        results: Vec::new(),
        errors: Vec::new(),
        checked: 0,
        skipped: Vec::new(),
        suppressed: Vec::new(),
        degraded: Vec::new(),
        configs: Vec::new(),
        discovery,
        components: crate::components::ComponentsReport::default(),
        timings: None,
    }
}

/// An absolute directory that is never created: `compare` only compares spellings.
fn base() -> PathBuf {
    std::env::temp_dir().join("poly-baseline-tests").join("repo")
}

#[test]
fn a_finding_in_an_excluded_file_is_not_reported_fixed() {
    let base = base();
    let baseline = baseline_over(&[("gen/a.py", "poly1:aa")]);

    // The same run without the exclusion is the control: the entry is then a confirmed fix.
    let covered = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec![".".to_owned()],
    );
    assert_eq!(
        covered.fixed_count(),
        1,
        "a run that covered the file confirms the recorded finding is gone"
    );

    let mut discovery = DiscoveryReport::default();
    discovery.excluded_paths.push(base.join("gen"));
    let excluded = compare(&mut run_with(discovery), &baseline, &base, vec![".".to_owned()]);
    assert_eq!(
        excluded.fixed_count(),
        0,
        "an excluded directory is not coverage, so its finding is not fixed"
    );
    assert_eq!(excluded.outside_scope_count(), 1);
}

#[test]
fn a_finding_beneath_an_excluded_directory_is_unchecked_too() {
    let base = base();
    let mut discovery = DiscoveryReport::default();
    discovery.excluded_paths.push(base.join("gen"));
    let baseline = baseline_over(&[("gen/a.py", "poly1:aa"), ("gen/sub/b.py", "poly1:bb")]);

    let compared = compare(&mut run_with(discovery), &baseline, &base, vec![".".to_owned()]);
    assert_eq!(compared.fixed_count(), 0, "{compared:?}");
    assert_eq!(
        compared.outside_scope_count(),
        2,
        "a pruned directory leaves every file beneath it unchecked"
    );
}

#[test]
fn one_excluded_file_does_not_make_its_siblings_unchecked() {
    let base = base();
    let mut discovery = DiscoveryReport::default();
    discovery.excluded_paths.push(base.join("gen/a.py"));
    let baseline = baseline_over(&[("gen/a.py", "poly1:aa"), ("gen/sub/b.py", "poly1:bb")]);

    let compared = compare(&mut run_with(discovery), &baseline, &base, vec![".".to_owned()]);
    assert_eq!(
        compared.fixed_count(),
        1,
        "only the excluded file is unchecked: {compared:?}"
    );
    assert_eq!(compared.outside_scope_count(), 1, "{compared:?}");
}

#[test]
fn a_scope_dot_is_the_baseline_directory_not_the_whole_filesystem() {
    let base = base().join("sub");
    // The baseline sits in `repo/sub`; this recorded finding is in `repo/src`, reached with `..`.
    let baseline = baseline_over(&[("../src/a.rs", "poly1:aa")]);

    let dotted = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec![".".to_owned()],
    );
    assert_eq!(
        dotted.fixed_count(),
        0,
        "`.` does not reach a parent directory, so the absence proves nothing"
    );
    assert_eq!(dotted.outside_scope_count(), 1);

    let parent = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec!["..".to_owned()],
    );
    assert_eq!(
        parent.fixed_count(),
        1,
        "`..` reaches it, so the run did cover the file"
    );
}

#[test]
fn a_scope_entry_does_not_reach_outside_it() {
    let base = base().join("sub");
    let baseline = baseline_over(&[("../../other/x.rs", "poly1:aa")]);

    let compared = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec!["..".to_owned()],
    );
    assert_eq!(compared.fixed_count(), 0, "{compared:?}");
    assert_eq!(compared.outside_scope_count(), 1);
}

#[test]
fn ordinary_descendant_matching_still_holds() {
    let base = base();
    let baseline = baseline_over(&[("src/a.rs", "poly1:aa")]);
    let deeper = baseline_over(&[("src/deep/a.rs", "poly1:bb")]);

    let compared = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec!["src".to_owned()],
    );
    assert_eq!(compared.fixed_count(), 1, "a scope entry covers the file itself");

    let under = compare(
        &mut run_with(DiscoveryReport::default()),
        &deeper,
        &base,
        vec!["src".to_owned()],
    );
    assert_eq!(under.fixed_count(), 1, "a scope entry covers everything beneath it");

    let sibling = compare(
        &mut run_with(DiscoveryReport::default()),
        &deeper,
        &base,
        vec!["src/a.rs".to_owned()],
    );
    assert_eq!(
        sibling.fixed_count(),
        0,
        "a file scope entry does not cover a sibling subtree"
    );
}

#[test]
fn a_trailing_dot_in_the_scope_covers_the_same_directory() {
    let base = base();
    let baseline = baseline_over(&[("a.py", "poly1:aa")]);
    let compared = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec!["./".to_owned()],
    );
    assert_eq!(compared.fixed_count(), 1, "{compared:?}");
}

#[test]
fn a_scope_outside_the_baseline_directory_is_reached_from_it() {
    let base = base().join("sub");
    let baseline = baseline_over(&[("../../other/x.rs", "poly1:aa")]);
    let compared = compare(
        &mut run_with(DiscoveryReport::default()),
        &baseline,
        &base,
        vec!["../..".to_owned()],
    );
    assert_eq!(compared.fixed_count(), 1, "{compared:?}");
}
