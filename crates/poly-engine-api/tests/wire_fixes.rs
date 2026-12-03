//! Alternative fixes across the component wire.

use poly_component_protocol::{WireApplicability, WireDiagnostic, WireEdit, WireFix, WireSeverity};
use poly_engine_api::component_wire::{diagnostic_from_wire, wire_diagnostic};
use poly_engine_api::engine::{Applicability, Diagnostic, Edit, Fix, Severity};

fn wire(fix: Vec<WireEdit>, fixes: Vec<WireFix>) -> WireDiagnostic {
    WireDiagnostic {
        engine: None,
        code: None,
        severity: WireSeverity::Warning,
        title: "t".into(),
        description: None,
        span: None,
        url: None,
        fix,
        metadata: Default::default(),
        rule_id: None,
        fingerprint: None,
        fixes,
    }
}

fn wire_edit(replacement: &str) -> WireEdit {
    WireEdit {
        start_byte: 0,
        end_byte: 1,
        replacement: replacement.into(),
    }
}

#[test]
fn a_component_that_sends_no_fixes_offers_fix_as_one_safe_fix() {
    let diagnostic = diagnostic_from_wire(wire(vec![wire_edit("a")], Vec::new()), "e").unwrap();

    assert_eq!(diagnostic.fix, vec![Edit::new(0, 1, "a")]);
    assert_eq!(
        diagnostic.fixes,
        vec![Fix::new(Applicability::Safe, vec![Edit::new(0, 1, "a")])]
    );
}

#[test]
fn an_empty_legacy_fix_keeps_the_safe_alias_derived_from_fixes() {
    let safe = WireFix {
        applicability: WireApplicability::Safe,
        description: None,
        edits: vec![wire_edit("s")],
    };

    let diagnostic = diagnostic_from_wire(wire(Vec::new(), vec![safe]), "e").unwrap();

    assert_eq!(diagnostic.fix, vec![Edit::new(0, 1, "s")]);
    assert_eq!(
        diagnostic.fixes,
        vec![Fix::new(Applicability::Safe, vec![Edit::new(0, 1, "s")])]
    );
}

#[test]
fn fixes_keep_their_applicability_and_description_both_ways() {
    let original = Diagnostic::new("e", Severity::Warning, "t").with_fixes(vec![
        Fix::new(Applicability::Safe, vec![Edit::new(0, 1, "s")]),
        Fix::new(Applicability::Unsafe, vec![Edit::new(2, 3, "u")]).with_description("risky".to_owned()),
        Fix::new(Applicability::Suggestion, vec![Edit::new(4, 5, "h")]),
    ]);

    let sent = wire_diagnostic(&original, "e");
    assert_eq!(sent.fixes[1].applicability, WireApplicability::Unsafe);
    assert_eq!(sent.fixes[1].description.as_deref(), Some("risky"));

    let back = diagnostic_from_wire(sent, "e").unwrap();
    assert_eq!(back.fixes, original.fixes);
    assert_eq!(back.fix, original.fix);
}

#[test]
fn an_offered_unsafe_alias_survives_the_round_trip() {
    let original = Diagnostic::new("e", Severity::Warning, "t")
        .with_fixes(vec![Fix::new(Applicability::Unsafe, vec![Edit::new(0, 1, "u")])])
        .offer_unsafe_fix();

    let back = diagnostic_from_wire(wire_diagnostic(&original, "e"), "e").unwrap();

    assert_eq!(back.fix, vec![Edit::new(0, 1, "u")]);
    assert_eq!(back.fixes[0].applicability, Applicability::Unsafe);
}
