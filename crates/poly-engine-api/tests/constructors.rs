//! The `#[non_exhaustive]` finding types are built through their constructors and setters.

use std::collections::BTreeMap;

use poly_engine_api::engine::{Diagnostic, Edit, Severity, Span};

#[test]
fn edit_new_sets_range_and_replacement() {
    let edit = Edit::new(3, 7, "fixed");

    assert_eq!(edit.start_byte, 3);
    assert_eq!(edit.end_byte, 7);
    assert_eq!(edit.replacement, "fixed");
}

#[test]
fn diagnostic_new_leaves_every_optional_field_empty() {
    let diagnostic = Diagnostic::new("ruff", Severity::Warning, "unused import");

    assert_eq!(diagnostic.engine, "ruff");
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.title, "unused import");
    assert_eq!(diagnostic.code, None);
    assert_eq!(diagnostic.description, None);
    assert_eq!(diagnostic.span, None);
    assert_eq!(diagnostic.url, None);
    assert!(diagnostic.fix.is_empty());
    assert!(diagnostic.metadata.is_empty());
}

#[test]
fn diagnostic_setters_populate_their_fields() {
    let span = Span {
        start_line: 1,
        start_col: 2,
        end_line: 3,
        end_col: 4,
    };
    let metadata = BTreeMap::from([("category".to_owned(), "style".to_owned())]);

    let diagnostic = Diagnostic::new("biome", Severity::Error, "bad")
        .with_code("X1".to_owned())
        .with_description("why".to_owned())
        .with_span(span)
        .with_url("https://example.test/x1".to_owned())
        .with_fix(vec![Edit::new(0, 1, "")])
        .with_metadata(metadata.clone());

    assert_eq!(diagnostic.code.as_deref(), Some("X1"));
    assert_eq!(diagnostic.description.as_deref(), Some("why"));
    assert_eq!(diagnostic.span, Some(span));
    assert_eq!(diagnostic.url.as_deref(), Some("https://example.test/x1"));
    assert_eq!(diagnostic.fix, vec![Edit::new(0, 1, "")]);
    assert_eq!(diagnostic.metadata, metadata);
}

#[test]
fn diagnostic_setters_accept_none_to_clear() {
    let diagnostic = Diagnostic::new("e", Severity::Info, "t")
        .with_code("X".to_owned())
        .with_code(None);

    assert_eq!(diagnostic.code, None);
}
