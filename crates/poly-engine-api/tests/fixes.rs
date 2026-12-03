//! Alternative fixes on a diagnostic: which one a fixing run applies, and how they serialize.

use poly_engine_api::engine::{Applicability, Diagnostic, Edit, Fix, Severity};

fn edit(replacement: &str) -> Vec<Edit> {
    vec![Edit::new(0, 1, replacement)]
}

fn fix(applicability: Applicability, replacement: &str) -> Fix {
    Fix::new(applicability, edit(replacement))
}

fn finding() -> Diagnostic {
    Diagnostic::new("ruff", Severity::Warning, "unused import")
}

#[test]
fn with_fix_lists_one_safe_fix_and_keeps_the_alias() {
    let diagnostic = finding().with_fix(edit("a"));

    assert_eq!(diagnostic.fix, edit("a"));
    assert_eq!(diagnostic.fixes, vec![fix(Applicability::Safe, "a")]);
}

#[test]
fn with_fix_of_no_edits_leaves_the_finding_unfixable() {
    let diagnostic = finding().with_fix(edit("a")).with_fix(Vec::new());

    assert!(diagnostic.fix.is_empty());
    assert!(diagnostic.fixes.is_empty());
}

#[test]
fn the_alias_is_the_first_safe_fix_not_the_first_fix() {
    let diagnostic = finding().with_fixes(vec![
        fix(Applicability::Unsafe, "u"),
        fix(Applicability::Safe, "s1"),
        fix(Applicability::Safe, "s2"),
    ]);

    assert_eq!(diagnostic.fix, edit("s1"));
    assert_eq!(diagnostic.fixes.len(), 3);
}

#[test]
fn alternatives_apply_at_most_one_fix() {
    let diagnostic = finding().with_fixes(vec![fix(Applicability::Safe, "s1"), fix(Applicability::Safe, "s2")]);

    assert_eq!(diagnostic.applicable_edits(false), edit("s1").as_slice());
    assert_eq!(diagnostic.applicable_edits(true), edit("s1").as_slice());
}

#[test]
fn an_unsafe_fix_applies_only_when_asked() {
    let diagnostic = finding().with_fixes(vec![fix(Applicability::Unsafe, "u")]);

    assert!(diagnostic.fix.is_empty(), "the alias carries safe fixes only");
    assert!(diagnostic.applicable_edits(false).is_empty());
    assert_eq!(diagnostic.applicable_edits(true), edit("u").as_slice());
}

#[test]
fn a_safe_fix_wins_over_an_unsafe_one_even_when_unsafe_fixes_are_on() {
    let diagnostic = finding().with_fixes(vec![fix(Applicability::Unsafe, "u"), fix(Applicability::Safe, "s")]);

    assert_eq!(diagnostic.applicable_edits(true), edit("s").as_slice());
}

#[test]
fn a_suggestion_is_never_applied() {
    let diagnostic = finding().with_fixes(vec![fix(Applicability::Suggestion, "hint")]);

    assert!(diagnostic.applicable_edits(false).is_empty());
    assert!(diagnostic.applicable_edits(true).is_empty());
}

#[test]
fn offering_the_unsafe_fix_puts_it_in_the_alias_without_relabelling_it() {
    let diagnostic = finding()
        .with_fixes(vec![fix(Applicability::Unsafe, "u")])
        .offer_unsafe_fix();

    assert_eq!(diagnostic.applicable_edits(false), edit("u").as_slice());
    assert_eq!(diagnostic.fixes[0].applicability, Applicability::Unsafe);
}

#[test]
fn offering_the_unsafe_fix_leaves_a_safe_alias_alone() {
    let diagnostic = finding()
        .with_fixes(vec![fix(Applicability::Unsafe, "u"), fix(Applicability::Safe, "s")])
        .offer_unsafe_fix();

    assert_eq!(diagnostic.fix, edit("s"));
}

#[test]
fn clearing_drops_the_alias_and_every_alternative() {
    let mut diagnostic = finding().with_fixes(vec![fix(Applicability::Safe, "s"), fix(Applicability::Unsafe, "u")]);
    diagnostic.clear_fixes();

    assert!(diagnostic.fix.is_empty());
    assert!(diagnostic.fixes.is_empty());
    assert!(diagnostic.applicable_edits(true).is_empty());
}

#[test]
fn fixes_serialize_with_their_applicability_and_deserialize_without_them() {
    let diagnostic = finding().with_fixes(vec![
        fix(Applicability::Safe, "s"),
        fix(Applicability::Unsafe, "u").with_description("remove it".to_owned()),
    ]);
    let json = serde_json::to_value(&diagnostic).unwrap();

    assert_eq!(json["fixes"][0]["applicability"], "safe");
    assert_eq!(json["fixes"][1]["applicability"], "unsafe");
    assert_eq!(json["fixes"][1]["description"], "remove it");
    assert_eq!(json["fix"][0]["replacement"], "s");

    let mut older = json;
    older.as_object_mut().unwrap().remove("fixes");
    let read: Diagnostic = serde_json::from_value(older).unwrap();
    assert!(read.fixes.is_empty(), "an older payload has no `fixes`");
    assert_eq!(read.fix, edit("s"));
}

#[test]
fn a_finding_without_fixes_serializes_neither_field() {
    let json = serde_json::to_value(finding()).unwrap();

    assert!(json.get("fix").is_none());
    assert!(json.get("fixes").is_none());
}
