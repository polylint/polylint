//! A `Config` built from a TOML string or table must be the same `Config` the identical document
//! produces on disk: there is one implementation of "what is a valid config", and only its entry
//! point differs.

use poly_config::LocalPathResolver;
use poly_core::Config;

const DOC: &str = r#"
extends = ["./base.toml"]

[defaults]
line_length = 97

[discovery]
exclude = ["generated/**"]

[lint.python.ruff]
select = ["E", "F"]

[rules]
dirs = ["rules"]

[cache]
dir = "cache"
"#;

/// `Config` has no `PartialEq`, so compare its full `Debug` rendering: every field, including the
/// resolved native side-configs and the projected cache directory.
fn assert_same_config(from_file: &Config, from_str: &Config, from_table: &Config) {
    let from_file = format!("{from_file:?}");
    assert_eq!(
        from_file,
        format!("{from_str:?}"),
        "the string form must resolve like the file it mirrors"
    );
    assert_eq!(
        from_file,
        format!("{from_table:?}"),
        "the table form must resolve like the file it mirrors"
    );
}

#[test]
fn from_toml_str_and_from_table_match_load_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("base.toml"), "[defaults]\nline_length = 88\n").unwrap();
    std::fs::write(dir.path().join("poly.local.toml"), "[discovery]\ngenerated = false\n").unwrap();
    std::fs::create_dir(dir.path().join("rules")).unwrap();
    let path = dir.path().join("poly.toml");
    std::fs::write(&path, DOC).unwrap();

    let from_file = Config::load_file_with(&path, &LocalPathResolver).expect("load the file");
    let from_str = Config::from_toml_str(DOC, dir.path(), &LocalPathResolver).expect("load the string");
    let from_table = Config::from_table(DOC.parse().unwrap(), dir.path(), &LocalPathResolver).expect("load the table");

    assert_same_config(&from_file, &from_str, &from_table);
    assert_eq!(
        from_str.defaults.line_length, 97,
        "the declaring document wins over its base"
    );
    assert!(!from_str.generated, "the sibling poly.local.toml applies to both");
    assert_eq!(
        from_str.cache_dir,
        Some(dir.path().join("cache")),
        "a relative cache dir anchors at the supplied base directory"
    );
}

#[test]
fn a_relative_extends_base_resolves_against_the_supplied_base_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("base.toml"), "[defaults]\nline_length = 81\n").unwrap();

    let config = Config::from_toml_str("extends = [\"./base.toml\"]\n", dir.path(), &LocalPathResolver)
        .expect("load the string");
    assert_eq!(config.defaults.line_length, 81);
}

/// The table form is the raw entry point; it must reject what the loader rejects.
#[test]
fn an_invalid_table_is_rejected_like_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = "[defaults]\nline_length = \"wide\"\n";
    let path = dir.path().join("poly.toml");
    std::fs::write(&path, src).unwrap();

    let file_error = Config::load_file_with(&path, &LocalPathResolver).expect_err("a file must fail");
    let table_error =
        Config::from_table(src.parse().unwrap(), dir.path(), &LocalPathResolver).expect_err("a table must fail");
    assert_eq!(
        file_error.root_cause().to_string(),
        table_error.root_cause().to_string(),
        "the same value is rejected for the same reason"
    );
}
