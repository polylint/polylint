//! Unit tests for the ast-grep engine, kept out of `lib.rs` for the module-size cap.

use super::*;
use poly_engine_api::config::GlobalDefaults;

fn cfg(options: toml::Table) -> EngineConfig {
    EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 4,
        options,
    }
}

fn make_src(path: &str, language: Language, content: &str) -> SourceFile {
    SourceFile {
        path: path.into(),
        language,
        content: content.into(),
    }
}

/// A `match` whose `Err(_)` arm silently discards the error, used across
/// these tests to exercise `swallowed-error` — an on-by-default Rust rule
/// that survived this pack's default-on audit. (`unwrap-used`,
/// `allow-attribute-without-reason`, and `undocumented-unsafe-block`, the
/// earlier exemplars, all shipped `off` after that audit; see their YAML
/// notes.)
const SWALLOWED_ERROR_SRC: &str =
    "fn f(r: Result<(), ()>) {\n    match r {\n        Ok(_) => {}\n        Err(_) => {}\n    }\n}\n";

/// An options table carrying host-supplied packs, the way `Config` writes them
/// from a run's `RulePackSource` (ADR 0105). The built-in pack stays on, so a
/// collision test exercises the real layering.
fn options_with_packs(packs: Vec<poly_config::RulePack>) -> toml::Table {
    let mut options = toml::Table::new();
    options.insert(
        "rule_packs".to_string(),
        toml::Value::Array(
            packs
                .iter()
                .map(|pack| toml::Value::try_from(pack).expect("a pack serializes"))
                .collect(),
        ),
    );
    options.insert(
        "rule_packs_digest".to_string(),
        toml::Value::String(poly_config::rule_packs::digest(&packs)),
    );
    options
}

fn options_with_pack(pack: poly_config::RulePack) -> toml::Table {
    options_with_packs(vec![pack])
}

fn rust_pack(id: &str, body: &str) -> poly_config::RulePack {
    poly_config::RulePack::new(
        "host",
        [format!(
            "id: {id}\nlanguage: rust\nseverity: warning\nmessage: from the host\n{body}"
        )],
    )
}

/// A host-supplied pack rule fires exactly as a directory rule does.
#[test]
fn a_source_pack_rule_fires() {
    let engine = AstGrepEngine;
    let pack = rust_pack("host-print", "rule:\n  pattern: println!($$$)\n");
    let src = make_src("m.rs", Language::Rust, "fn f() {\n    println!(\"x\");\n}\n");
    let diags = engine.lint(&src, &cfg(options_with_pack(pack))).unwrap();
    assert!(
        diags.iter().any(|d| d.code.as_deref() == Some("host-print")),
        "the pack's rule must produce a finding; got: {diags:?}"
    );
}

/// A later source pack replaces an earlier one of the same id; the source's
/// returned order is its layering order.
#[test]
fn a_later_source_pack_replaces_an_earlier_one_of_same_id() {
    let engine = AstGrepEngine;
    let first = rust_pack("dup", "rule:\n  pattern: first_pattern()\n");
    let second = rust_pack("dup", "rule:\n  pattern: second_pattern()\n");
    let options = options_with_packs(vec![first, second]);
    // Only the second pack's pattern fires; the first's is gone.
    let src = make_src("m.rs", Language::Rust, "fn f() {\n    second_pattern();\n}\n");
    let diags = engine.lint(&src, &cfg(options.clone())).unwrap();
    assert!(
        diags.iter().any(|d| d.code.as_deref() == Some("dup")),
        "the later pack's rule must fire; got: {diags:?}"
    );
    let first_src = make_src("m.rs", Language::Rust, "fn f() {\n    first_pattern();\n}\n");
    let first_diags = engine.lint(&first_src, &cfg(options)).unwrap();
    assert!(
        !first_diags.iter().any(|d| d.code.as_deref() == Some("dup")),
        "the replaced pack's pattern must not fire; got: {first_diags:?}"
    );
}

/// A host-supplied rule sharing a built-in rule's id replaces it outright,
/// exactly as a directory rule does: the pack's `swallowed-error` pattern
/// must not also run.
#[test]
fn a_source_pack_rule_displaces_a_builtin_rule_of_same_id() {
    let engine = AstGrepEngine;
    let pack = rust_pack("swallowed-error", "rule:\n  pattern: totally_custom_pattern()\n");
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(options_with_pack(pack))).unwrap();
    assert!(
        !diags.iter().any(|d| d.code.as_deref() == Some("swallowed-error")),
        "the host's rule replaces the built-in one, it does not run alongside it; got: {diags:?}"
    );
}

/// A source pack's rule is listed as a user rule.
#[test]
fn list_rules_includes_a_source_pack_rule() {
    let pack = rust_pack("host-print", "rule:\n  pattern: println!($$$)\n");
    let listings = list_rules(&[], &cfg(options_with_pack(pack))).unwrap();
    let rule = listed(&listings, "rust", "host-print");
    assert_eq!(rule.source, RuleSource::User);
    assert!(rule.enabled);
}

/// A source that fails is reported, not silently ignored: the engine bails
/// on every file instead of claiming the file is clean.
#[test]
fn a_rule_pack_error_is_reported_by_lint() {
    let mut options = toml::Table::new();
    options.insert(
        "rule_packs_error".to_string(),
        toml::Value::String("the host generator failed".to_string()),
    );
    let engine = AstGrepEngine;
    let src = make_src("m.rs", Language::Rust, "fn f() {}\n");
    let error = engine
        .lint(&src, &cfg(options))
        .expect_err("the source error propagates");
    assert!(format!("{error:#}").contains("the host generator failed"), "{error:#}");
}

/// With no options at all (mirroring an `EngineConfig` built without going
/// through `Config`), the built-in pack is still on: a Rust file with an
/// undocumented `unsafe` block gets flagged even though no `[rules]
/// dirs`/`select` was ever configured. Reverting `builtin_pack_enabled`'s
/// default from `true` to `false` (or removing the pack merge in
/// `resolve_rules`) makes this fail with an empty diagnostics vec.
#[test]
fn builtin_pack_fires_by_default_with_no_config() {
    let engine = AstGrepEngine;
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(toml::Table::new())).unwrap();
    assert!(
        diags.iter().any(|d| d.code.as_deref() == Some("swallowed-error")),
        "expected the default-on `swallowed-error` built-in rule to fire; got: {diags:?}"
    );
}

/// `[rules] builtin = false` (`builtin_pack_enabled = false` in the
/// resolved options) must silence the pack entirely.
#[test]
fn builtin_pack_can_be_disabled() {
    let engine = AstGrepEngine;
    let mut options = toml::Table::new();
    options.insert("builtin_pack_enabled".to_string(), toml::Value::Boolean(false));
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(options)).unwrap();
    assert!(
        diags.is_empty(),
        "builtin_pack_enabled = false must disable the pack; got: {diags:?}"
    );
}

/// `extend_select` turns on a built-in rule that ships `severity: off`
/// (opt-in) — here `todo-marker`, which fires on a `// TODO` comment.
#[test]
fn extend_select_enables_an_off_rule() {
    let engine = AstGrepEngine;
    let mut options = toml::Table::new();
    options.insert(
        "extend_select".to_string(),
        toml::Value::Array(vec![toml::Value::String("todo-marker".to_string())]),
    );
    let src = make_src("m.rs", Language::Rust, "// TODO: fix this\nfn f() {}\n");
    let diags = engine.lint(&src, &cfg(options)).unwrap();
    assert!(
        diags.iter().any(|d| d.code.as_deref() == Some("todo-marker")),
        "extend_select must enable the off-by-default todo-marker rule; got: {diags:?}"
    );
}

/// Without `extend_select`, the same off-by-default rule stays silent.
#[test]
fn off_rule_stays_silent_without_extend_select() {
    let engine = AstGrepEngine;
    let src = make_src("m.rs", Language::Rust, "// TODO: fix this\nfn f() {}\n");
    let diags = engine.lint(&src, &cfg(toml::Table::new())).unwrap();
    assert!(
        !diags.iter().any(|d| d.code.as_deref() == Some("todo-marker")),
        "todo-marker ships `severity: off` and must not fire unselected; got: {diags:?}"
    );
}

/// `ignore` turns off a built-in rule that is normally on by default.
#[test]
fn ignore_disables_an_on_rule() {
    let engine = AstGrepEngine;
    let mut options = toml::Table::new();
    options.insert(
        "ignore".to_string(),
        toml::Value::Array(vec![toml::Value::String("swallowed-error".to_string())]),
    );
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(options)).unwrap();
    assert!(
        !diags.iter().any(|d| d.code.as_deref() == Some("swallowed-error")),
        "ignore must disable the on-by-default swallowed-error rule; got: {diags:?}"
    );
}

/// `[lint.astgrep.rules.<id>] level` overrides a fired diagnostic's
/// severity, same vocabulary as every other backend (ADR 0016).
#[test]
fn rule_level_override_changes_severity() {
    let engine = AstGrepEngine;
    let mut rules_table = toml::Table::new();
    let mut rule_opts = toml::Table::new();
    rule_opts.insert("level".to_string(), toml::Value::String("error".to_string()));
    rules_table.insert("swallowed-error".to_string(), toml::Value::Table(rule_opts));
    let mut options = toml::Table::new();
    options.insert("rules".to_string(), toml::Value::Table(rules_table));
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(options)).unwrap();
    let hit = diags
        .iter()
        .find(|d| d.code.as_deref() == Some("swallowed-error"))
        .unwrap_or_else(|| panic!("expected swallowed-error; got: {diags:?}"));
    assert_eq!(hit.severity, poly_engine_api::engine::Severity::Error);
}

/// `provides_language_lint` must agree with `lint`: Rust has built-in
/// coverage by default, but a language the pack has no rules for (and no
/// user dir provides either) must not falsely claim coverage merely
/// because the (enabled) pack exists for *other* languages.
#[test]
fn provides_language_lint_matches_actual_coverage() {
    let engine = AstGrepEngine;
    let c = cfg(toml::Table::new());
    assert!(engine.provides_language_lint(&Language::Rust, &c));
    assert!(!engine.provides_language_lint(&Language::Other("cobol".to_string()), &c));
}

/// A user rule sharing a built-in rule's id replaces it outright — the
/// pack fills gaps, it does not override user intent. A user's own
/// `swallowed-error` rule with a distinct pattern (and a
/// distinct message) must be the one that fires, not the pack's.
#[test]
fn user_rule_overrides_builtin_rule_of_same_id() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("swallowed-error.yml"),
        "id: swallowed-error\nlanguage: rust\nseverity: warning\nmessage: custom override message\nrule:\n  pattern: totally_custom_pattern()\n",
    )
    .unwrap();
    let dirs = vec![dir.path().to_string_lossy().into_owned()];
    let hash = rules::rules_hash(&dirs);
    let mut options = toml::Table::new();
    options.insert(
        "rules_dirs".to_string(),
        toml::Value::Array(dirs.iter().cloned().map(toml::Value::String).collect()),
    );
    options.insert("rules_hash".to_string(), toml::Value::String(hash));

    let engine = AstGrepEngine;
    // The pack's own swallowed-error pattern (`Err(_) => {}`) must NOT fire
    // (proves the user's rule replaced it, rather than both running).
    let src = make_src("m.rs", Language::Rust, SWALLOWED_ERROR_SRC);
    let diags = engine.lint(&src, &cfg(options)).unwrap();
    assert!(
        !diags.iter().any(|d| d.code.as_deref() == Some("swallowed-error")),
        "user's swallowed-error rule (which doesn't match `Err(_) => {{}}`) must \
         fully replace the built-in one, not run alongside it; got: {diags:?}"
    );
}
// ── `list_rules`: the rule-listing surface (`poly rules list`, MCP `rules`) ──

/// Look up one listed rule by (language, id) — an id alone is ambiguous,
/// since the pack ships `todo-marker` once per language.
fn listed<'a>(listings: &'a [RuleListing], language: &str, id: &str) -> &'a RuleListing {
    listings
        .iter()
        .find(|listing| listing.language == language && listing.id == id)
        .unwrap_or_else(|| panic!("expected {language}/{id} in the listing; got: {listings:?}"))
}

/// An options table pointing at a temp dir holding one user rule file.
fn user_rule_options(dir: &std::path::Path) -> (Vec<String>, toml::Table) {
    let dirs = vec![dir.to_string_lossy().into_owned()];
    let mut options = toml::Table::new();
    options.insert(
        "rules_dirs".to_string(),
        toml::Value::Array(dirs.iter().cloned().map(toml::Value::String).collect()),
    );
    options.insert("rules_hash".to_string(), toml::Value::String(rules::rules_hash(&dirs)));
    (dirs, options)
}

/// The built-in pack is listed with no config at all — the defect this
/// listing exists to close was a user who could not find out where a
/// `force-cast` warning came from.
#[test]
fn list_rules_includes_builtin_pack_rules() {
    let listings = list_rules(&[], &cfg(toml::Table::new())).unwrap();
    let rule = listed(&listings, "rust", "swallowed-error");
    assert_eq!(rule.source, RuleSource::Builtin);
    assert_eq!(rule.default_severity, "warning");
    assert_eq!(rule.severity, "warning");
    assert!(rule.enabled, "swallowed-error ships on by default");
    assert_eq!(listed(&listings, "swift", "force-cast").source, RuleSource::Builtin);
    assert_eq!(
        listings.len(),
        42,
        "every pack rule must be listed, not only the active ones"
    );
}

/// An opt-in (`severity: off`) rule is listed rather than hidden, and is
/// marked off in both the declared and the effective column.
#[test]
fn list_rules_lists_an_off_rule_and_marks_it_off() {
    let listings = list_rules(&[], &cfg(toml::Table::new())).unwrap();
    let rule = listed(&listings, "rust", "todo-marker");
    assert_eq!(rule.default_severity, "off");
    assert_eq!(rule.severity, "off");
    assert!(!rule.enabled);
}

/// `[rules] builtin = false` removes the pack from the listing, exactly as
/// it removes it from a scan.
#[test]
fn list_rules_omits_the_pack_when_builtin_is_disabled() {
    let mut options = toml::Table::new();
    options.insert("builtin_pack_enabled".to_string(), toml::Value::Boolean(false));
    let listings = list_rules(&[], &cfg(options)).unwrap();
    assert!(
        listings.is_empty(),
        "builtin = false with no user dirs must list nothing; got: {listings:?}"
    );
}

/// A user rule sharing a pack rule's id is listed **once**, as the user's —
/// the merge semantics `resolve_rules` applies, not two rows.
#[test]
fn list_rules_shows_a_user_override_once_and_as_the_users() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("swallowed-error.yml"),
        "id: swallowed-error\nlanguage: rust\nseverity: error\nmessage: custom\nrule:\n  pattern: custom_pattern()\n",
    )
    .unwrap();
    let (dirs, options) = user_rule_options(dir.path());

    let listings = list_rules(&dirs, &cfg(options)).unwrap();
    let matching: Vec<&RuleListing> = listings
        .iter()
        .filter(|listing| listing.id == "swallowed-error")
        .collect();
    assert_eq!(matching.len(), 1, "one row per id, not one per source: {matching:?}");
    assert_eq!(matching[0].source, RuleSource::User);
    assert_eq!(
        matching[0].default_severity, "error",
        "the user's severity, not the pack's"
    );
}

/// `ignore` moves an on-by-default pack rule to off in the listing.
#[test]
fn list_rules_reflects_ignore() {
    let mut options = toml::Table::new();
    options.insert(
        "ignore".to_string(),
        toml::Value::Array(vec![toml::Value::String("swallowed-error".to_string())]),
    );
    let listings = list_rules(&[], &cfg(options)).unwrap();
    let rule = listed(&listings, "rust", "swallowed-error");
    assert!(!rule.enabled, "ignored rule must not read as enabled");
    assert_eq!(rule.severity, "off");
    assert_eq!(rule.default_severity, "warning", "the declared default is unchanged");
}

/// `extend_select` moves an off-by-default pack rule to on, reported at the
/// `warning` an opted-in rule actually fires at.
#[test]
fn list_rules_reflects_extend_select() {
    let mut options = toml::Table::new();
    options.insert(
        "extend_select".to_string(),
        toml::Value::Array(vec![toml::Value::String("todo-marker".to_string())]),
    );
    let listings = list_rules(&[], &cfg(options)).unwrap();
    let rule = listed(&listings, "rust", "todo-marker");
    assert!(rule.enabled);
    assert_eq!(rule.severity, "warning");
    assert_eq!(rule.default_severity, "off");
}

/// `select` replaces the default active set outright.
#[test]
fn list_rules_reflects_select_replacing_the_default_set() {
    let mut options = toml::Table::new();
    options.insert(
        "select".to_string(),
        toml::Value::Array(vec![toml::Value::String("todo-marker".to_string())]),
    );
    let listings = list_rules(&[], &cfg(options)).unwrap();
    assert!(listed(&listings, "rust", "todo-marker").enabled);
    assert!(
        !listed(&listings, "rust", "swallowed-error").enabled,
        "select replaces the default set, so an unselected on-by-default rule is off"
    );
}

/// `[lint.astgrep.rules.<id>] level` moves a rule's reported severity.
#[test]
fn list_rules_reflects_a_level_override() {
    let mut rule_opts = toml::Table::new();
    rule_opts.insert("level".to_string(), toml::Value::String("error".to_string()));
    let mut rules_table = toml::Table::new();
    rules_table.insert("swallowed-error".to_string(), toml::Value::Table(rule_opts));
    let mut options = toml::Table::new();
    options.insert("rules".to_string(), toml::Value::Table(rules_table));

    let listings = list_rules(&[], &cfg(options)).unwrap();
    let rule = listed(&listings, "rust", "swallowed-error");
    assert_eq!(rule.severity, "error", "the level override is the effective severity");
    assert_eq!(rule.default_severity, "warning");
}

/// The listing's effective severity must equal the severity a real
/// diagnostic carries. `effective_severity_name` mirrors
/// `map::resolve_severity` (a private fn in another module); this is the
/// guard that keeps the two from drifting apart.
#[test]
fn listing_severity_matches_the_reported_diagnostic() {
    let engine = AstGrepEngine;

    let mut level_opts = toml::Table::new();
    let mut rule_opts = toml::Table::new();
    rule_opts.insert("level".to_string(), toml::Value::String("info".to_string()));
    let mut rules_table = toml::Table::new();
    rules_table.insert("swallowed-error".to_string(), toml::Value::Table(rule_opts));
    level_opts.insert("rules".to_string(), toml::Value::Table(rules_table));

    let mut opt_in_opts = toml::Table::new();
    opt_in_opts.insert(
        "extend_select".to_string(),
        toml::Value::Array(vec![toml::Value::String("todo-marker".to_string())]),
    );

    for (options, id, source) in [
        (toml::Table::new(), "swallowed-error", SWALLOWED_ERROR_SRC),
        (level_opts, "swallowed-error", SWALLOWED_ERROR_SRC),
        (opt_in_opts, "todo-marker", "// TODO: fix this\nfn f() {}\n"),
    ] {
        let config = cfg(options);
        let listing = list_rules(&[], &config).unwrap();
        let listed_rule = listed(&listing, "rust", id);
        let src = make_src("m.rs", Language::Rust, source);
        let diags = engine.lint(&src, &config).unwrap();
        let diagnostic = diags
            .iter()
            .find(|d| d.code.as_deref() == Some(id))
            .unwrap_or_else(|| panic!("expected {id} to fire; got: {diags:?}"));
        assert_eq!(
            listed_rule.severity,
            severity_name(diagnostic.severity),
            "listing severity for {id} must match the reported diagnostic"
        );
    }
}
