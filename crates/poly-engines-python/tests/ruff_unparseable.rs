//! A Python file the formatter cannot parse is declined, not failed: the input is not Python, which
//! is a fact about the tree, not a defect in poly.

use poly_engine_api::{
    config::{EngineConfig, GlobalDefaults},
    declined::Declined,
    engine::{Engine, SourceFile},
    language::Language,
};
use poly_engines_python::ruff::RuffEngine;

fn format_error(content: &str) -> anyhow::Error {
    let config = EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 4,
        options: Default::default(),
    };
    let src = SourceFile {
        path: "fixture.py".into(),
        language: Language::Python,
        content: content.into(),
    };
    RuffEngine.format(&src, &config).unwrap_err()
}

#[test]
fn unparseable_python_is_declined_with_the_language_named() {
    for content in [
        "class {{folder_name}}:\n    pass\n",
        "def broken(:\n    pass\n",
        "x = = 1\n",
    ] {
        let error = format_error(content);
        assert_eq!(
            Declined::reason(&error),
            Some("source does not parse as Python"),
            "{content:?}: {error:#}"
        );
    }
}
