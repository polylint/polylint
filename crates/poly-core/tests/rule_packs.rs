//! Host-supplied ast-grep rule packs (ADR 0105): a `RulePackSource` carried in
//! the run's `RunContext` lints like a directory pack, its declared ignores and
//! the report's own filters apply, and a changed pack changes the cache key.
#![cfg(feature = "all-engines")]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_config::trust::TrustMode;
use poly_config::{RulePack, RulePackSource, RunContext};
use poly_core::runner::SuppressionReason;
use poly_core::{Config, Kind, LintRun, RunOptions, lint_run};

/// A `match` whose `Err(_)` arm silently discards the error: the built-in
/// `swallowed-error` rule's own target.
const SWALLOWED_ERROR_SRC: &str =
    "fn f(r: Result<(), ()>) {\n    match r {\n        Ok(_) => {}\n        Err(_) => {}\n    }\n}\n";

/// An in-memory source: the shape a host holding its rule set in its binary or
/// generating it at start-up uses.
#[derive(Debug)]
struct MemoryPacks {
    packs: Vec<RulePack>,
}

impl RulePackSource for MemoryPacks {
    fn packs(&self) -> anyhow::Result<Vec<RulePack>> {
        Ok(self.packs.clone())
    }
}

fn context(packs: Vec<RulePack>) -> Arc<RunContext> {
    Arc::new(
        RunContext::builder(TrustMode::Unenforced)
            .rule_pack_source(Arc::new(MemoryPacks { packs }))
            .build(),
    )
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn opts(context: Option<Arc<RunContext>>, cached: bool) -> RunOptions {
    RunOptions {
        no_cache: !cached,
        jobs: Some(1),
        explicit_config: true,
        context,
        ..RunOptions::default()
    }
}

fn config(per_file_ignores: BTreeMap<String, Vec<String>>, cache_dir: Option<PathBuf>) -> Config {
    Config {
        rules_builtin_pack: false,
        per_file_ignores,
        cache_dir,
        ..Config::default()
    }
}

/// Every `(path, code)` pair the run still reports.
fn reported(run: &LintRun) -> Vec<(PathBuf, String)> {
    run.results
        .iter()
        .flat_map(|result| {
            result
                .diagnostics
                .iter()
                .filter_map(|diagnostic| diagnostic.code.clone().map(|code| (result.path.clone(), code)))
        })
        .collect()
}

/// Whether the run dropped `code` for `path` for `reason`.
fn suppressed(run: &LintRun, path: &Path, code: &str, reason: SuppressionReason) -> bool {
    run.suppressed
        .iter()
        .any(|entry| entry.path == path && entry.code().as_deref() == Some(code) && entry.reason == reason)
}

/// A print rule as a host would supply it: rule-level `ignores:` and a pack-level
/// path exclusion, both named with globs a directory rule could declare.
fn print_pack() -> RulePack {
    RulePack::new(
        "host-rules",
        [concat!(
            "id: host-print\n",
            "language: rust\n",
            "severity: warning\n",
            "message: use the host logger\n",
            "ignores:\n",
            "  - \"**/generated/**\"\n",
            "rule:\n",
            "  pattern: println!($$$)\n"
        )
        .to_owned()],
    )
    .with_path_ignores(["**/third_party/**".to_owned()])
}

/// A repo whose `src/` holds one matching file per filter under test.
fn print_repo() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, PathBuf) {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().to_path_buf();
    let active = root.join("src/active.rs");
    let generated = root.join("src/generated/out.rs");
    let vendored = root.join("src/third_party/out.rs");
    let inline = root.join("src/inline.rs");
    for path in [&active, &generated, &vendored] {
        write(path, "fn f() {\n    println!(\"x\");\n}\n");
    }
    write(
        &inline,
        "fn f() {\n    // poly: allow[host-print] deliberate stdout in the CLI entry point\n    println!(\"x\");\n}\n",
    );
    (repo, active, generated, vendored, inline)
}

fn lint_print_pack(root: &Path, per_file_ignores: BTreeMap<String, Vec<String>>) -> LintRun {
    lint_run(
        &[root.to_path_buf()],
        &config(per_file_ignores, None),
        &opts(Some(context(vec![print_pack()])), false),
        false,
        false,
    )
    .unwrap()
}

/// Acceptance 1: an in-memory pack's rule produces findings, and the rule's own
/// `ignores:`, the pack's `path_ignores` and in-source suppression each drop it
/// exactly as for a directory pack.
#[test]
fn an_in_memory_pack_lints_and_honours_its_declared_ignores() {
    let (repo, active, generated, vendored, inline) = print_repo();
    let run = lint_print_pack(repo.path(), BTreeMap::new());
    let found = reported(&run);
    assert!(
        found.iter().any(|(path, code)| path == &active && code == "host-print"),
        "the pack's rule must fire on an unfiltered file; got: {found:?}"
    );
    for (path, label) in [
        (&generated, "the rule's own ignores:"),
        (&vendored, "the pack's path_ignores"),
        (&inline, "in-source suppression"),
    ] {
        assert!(
            !found
                .iter()
                .any(|(reported, code)| reported == path && code == "host-print"),
            "{label} must drop the finding for {}; got: {found:?}",
            path.display()
        );
    }
    assert!(
        suppressed(&run, &generated, "host-print", SuppressionReason::DefaultPathExclusion),
        "the rule's own ignores: must be the recorded reason: {:?}",
        run.suppressed
    );
    assert!(
        suppressed(&run, &vendored, "host-print", SuppressionReason::DefaultPathExclusion),
        "the pack's path_ignores must be the recorded reason: {:?}",
        run.suppressed
    );
    assert!(
        suppressed(&run, &inline, "host-print", SuppressionReason::InlineSuppression),
        "the directive must be the recorded reason: {:?}",
        run.suppressed
    );
}

/// Acceptance 1, continuation: `[per-file-ignores]` applies to a source pack
/// rule exactly as it does to a directory rule.
///
/// Run separately because a `[per-file-ignores]` entry naming the rule replaces
/// its declared default exclusions, which would withdraw the globs the test
/// above asserts.
#[test]
fn a_source_pack_rule_is_subject_to_per_file_ignores() {
    let (repo, _, _, _, _) = print_repo();
    let ignored = repo.path().join("src/ignored.rs");
    write(&ignored, "fn f() {\n    println!(\"x\");\n}\n");
    let mut per_file_ignores = BTreeMap::new();
    per_file_ignores.insert("**/ignored.rs".to_owned(), vec!["host-print".to_owned()]);
    let run = lint_print_pack(repo.path(), per_file_ignores);
    assert!(
        !reported(&run)
            .iter()
            .any(|(path, code)| path == &ignored && code == "host-print"),
        "per-file-ignores must drop the finding: {:?}",
        reported(&run)
    );
    assert!(
        suppressed(&run, &ignored, "host-print", SuppressionReason::PerFileIgnore),
        "per-file-ignores must be the recorded reason: {:?}",
        run.suppressed
    );
}

/// Acceptance 2: changing a pack's YAML changes the engine's cache key and the
/// next run's result — a cached answer from the old pack is never served.
#[test]
fn a_changed_pack_changes_the_cache_key_and_the_result() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let source = root.join("src/a.rs");
    write(&source, "fn f() {\n    println!(\"x\");\n}\n");
    let cache = root.join("cache");

    let print_rule = RulePack::new(
        "cache-rules",
        [
            "id: cache-probe\nlanguage: rust\nseverity: warning\nmessage: prints\nrule:\n  pattern: println!($$$)\n"
                .to_owned(),
        ],
    );
    let eprint_rule = RulePack::new(
        "cache-rules",
        [
            "id: cache-probe\nlanguage: rust\nseverity: warning\nmessage: prints\nrule:\n  pattern: eprintln!($$$)\n"
                .to_owned(),
        ],
    );

    let run = |pack: RulePack| {
        let context = context(vec![pack]);
        lint_run(
            &[root.to_path_buf()],
            &config(BTreeMap::new(), Some(cache.clone())),
            &opts(Some(context), true),
            false,
            false,
        )
        .unwrap()
    };

    let first = run(print_rule.clone());
    assert!(
        reported(&first).iter().any(|(_, code)| code == "cache-probe"),
        "the first pack must report its finding: {:?}",
        reported(&first)
    );
    assert!(
        cache_has_entries(&cache),
        "the first run must have written a cache entry for this test to mean anything"
    );

    // The key input itself changes: the digest folded into the engine's options.
    let digest = |pack: RulePack| {
        let context = context(vec![pack]);
        let _entered = context.enter();
        config(BTreeMap::new(), None)
            .engine_config(&poly_core::Language::Rust, "astgrep", Kind::Lint)
            .options
            .get("rule_packs_digest")
            .and_then(toml::Value::as_str)
            .expect("the pack digest is in the options")
            .to_owned()
    };
    assert_ne!(
        digest(print_rule),
        digest(eprint_rule.clone()),
        "a changed pack must change the digest that enters the cache key"
    );

    let second = run(eprint_rule);
    assert!(
        !reported(&second).iter().any(|(_, code)| code == "cache-probe"),
        "the second run must not replay the first pack's finding: {:?}",
        reported(&second)
    );
}

fn cache_has_entries(cache: &Path) -> bool {
    let Ok(entries) = fs::read_dir(cache) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.is_file() || (path.is_dir() && cache_has_entries(&path))
    })
}

/// Acceptance 3: a source rule id that collides with a built-in resolves the way
/// a directory rule does — the host's rule wins outright, and the built-in rule
/// fires in the same repo only when the source does not supply that id.
#[test]
fn a_source_rule_colliding_with_a_builtin_wins() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(&root.join("src/m.rs"), SWALLOWED_ERROR_SRC);

    let builtin_only = lint_run(
        &[root.to_path_buf()],
        &Config::default(),
        &opts(None, false),
        false,
        false,
    )
    .unwrap();
    assert!(
        reported(&builtin_only)
            .iter()
            .any(|(_, code)| code == "swallowed-error"),
        "the built-in rule must fire with no source, or this test proves nothing: {:?}",
        reported(&builtin_only)
    );

    let override_pack = RulePack::new(
        "host-rules",
        ["id: swallowed-error\nlanguage: rust\nseverity: warning\nmessage: the host's own rule\nrule:\n  pattern: totally_custom_pattern()\n".to_owned()],
    );
    let overridden = lint_run(
        &[root.to_path_buf()],
        &Config::default(),
        &opts(Some(context(vec![override_pack])), false),
        false,
        false,
    )
    .unwrap();
    assert!(
        !reported(&overridden).iter().any(|(_, code)| code == "swallowed-error"),
        "the host's rule of the same id must replace the built-in one, not run with it: {:?}",
        reported(&overridden)
    );
}

/// Acceptance 4: with no source given, the run is the one it was before —
/// the built-in pack lints by itself.
#[test]
fn a_run_without_a_source_is_unchanged() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write(&root.join("src/m.rs"), SWALLOWED_ERROR_SRC);
    let run = lint_run(
        &[root.to_path_buf()],
        &Config::default(),
        &opts(None, false),
        false,
        false,
    )
    .unwrap();
    assert!(
        reported(&run).iter().any(|(_, code)| code == "swallowed-error"),
        "the built-in pack must still run with no source: {:?}",
        reported(&run)
    );
}
