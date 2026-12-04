use super::*;

/// Every reason constant of `skips.rs` and the runner maps to its own kind; a reason that no
/// constant produces maps to `other`, never to a neighbour.
#[test]
fn each_skip_reason_maps_to_the_kind_of_the_constant_that_produced_it() {
    let cases: [(&str, SkipKind); 18] = [
        (NO_ENGINE_SKIP, SkipKind::NoEngine),
        (FILTERED_SKIP, SkipKind::Filtered),
        (
            "every engine disabled by config: [lint.python.ruff]",
            SkipKind::EnginesDisabled,
        ),
        ("no lint rules for Kotlin", SkipKind::NoLintRules),
        ("no lint rules for Kotlin (quality metrics only)", SkipKind::QualityOnly),
        (GENERATED_SKIP, SkipKind::Generated),
        (super::super::HASH_STAMPED_SKIP, SkipKind::HashStamped),
        (super::super::INVALID_UTF8_SKIP, SkipKind::InvalidUtf8),
        (
            "file is not valid UTF-8 at byte 6; text formatting was skipped: 2 byte(s) do not form a valid UTF-8 sequence",
            SkipKind::InvalidUtf8,
        ),
        (BINARY_SKIP, SkipKind::Binary),
        ("file too large (11 bytes > 10 bytes)", SkipKind::FileTooLarge),
        (LOCKFILE_SKIP, SkipKind::Lockfile),
        (
            "`--only ty` selects nothing here: `[python] backend` is unset",
            SkipKind::Withdrawn,
        ),
        ("component not installed: python (offline)", SkipKind::ComponentMissing),
        (
            "component: every engine disabled by config: x",
            SkipKind::ComponentMissing,
        ),
        ("Go-templated YAML", SkipKind::Other),
        ("", SkipKind::Other),
        ("binary file with more words", SkipKind::Other),
    ];
    for (reason, kind) in cases {
        assert_eq!(SkipKind::of(reason), kind, "{reason:?}");
    }
}

#[test]
fn a_spoofed_component_reason_keeps_the_component_kind() {
    let escaped = super::super::skips::Withdrawal::component_missing(FILTERED_SKIP).reason();
    assert_eq!(SkipKind::of(&escaped), SkipKind::ComponentMissing, "{escaped:?}");
}

#[test]
fn a_skipped_file_serializes_its_kind_beside_the_unchanged_reason() {
    let entry = SkippedFile {
        path: PathBuf::from("Cargo.lock"),
        reason: LOCKFILE_SKIP.to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&entry).unwrap(),
        serde_json::json!({"path": "Cargo.lock", "reason": "lock file", "kind": "lockfile"})
    );
}

#[test]
fn errors_serialize_a_run_error_kind_on_both_sides() {
    let lint = LintError {
        path: PathBuf::from("a.py"),
        message: "boom".to_owned(),
    };
    let format = FormatError {
        path: PathBuf::from("a.py"),
        message: "boom".to_owned(),
    };
    let expected = serde_json::json!({"path": "a.py", "message": "boom", "kind": "run_error"});
    assert_eq!(serde_json::to_value(&lint).unwrap(), expected);
    assert_eq!(serde_json::to_value(&format).unwrap(), expected);
}
