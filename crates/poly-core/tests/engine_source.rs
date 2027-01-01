//! Supported per-run engine registration (ADR 0104, issue #254).
//!
//! A host embeds poly and adds an engine to one run through an [`EngineSource`] attached to that
//! run's [`RunContext`]: the engine's findings land in the report, concurrent runs keep their own
//! engines, two sources that return an engine of one name and version never share cache entries,
//! and a source may not take a name a built-in engine already plans.
#![cfg(feature = "all-engines")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::config::EngineConfig;
use poly_core::engine::{EngineSource, EngineSourceBuilder, PlanPolicy, SourceFile};
use poly_core::{Capabilities, Config, Diagnostic, Engine, Language, LintRun, RunOptions, Severity, lint_run};

const ENGINE: &str = "toy-check";
const CODE: &str = "TOY001";

/// A lint-only engine for Elixir (a language no tier-1 backend lints), reporting one finding per
/// file and counting how often it ran.
#[derive(Debug)]
struct ToyCheck {
    title: &'static str,
    calls: Arc<AtomicUsize>,
}

impl Engine for ToyCheck {
    fn name(&self) -> &'static str {
        ENGINE
    }

    fn languages(&self) -> &'static [Language] {
        &[Language::Elixir]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            ..Capabilities::default()
        }
    }

    fn version(&self) -> &str {
        "1"
    }

    fn lint(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![
            Diagnostic::new(ENGINE, Severity::Warning, self.title).with_code(CODE.to_owned()),
        ])
    }
}

/// A per-run source returning its engines for the languages they declare.
struct Source {
    identity: String,
    engines: Vec<Arc<dyn Engine>>,
}

impl Source {
    fn new(identity: &str, engines: Vec<Arc<dyn Engine>>) -> Self {
        Self {
            identity: identity.to_owned(),
            engines,
        }
    }
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("identity", &self.identity)
            .field("engines", &self.engines.len())
            .finish()
    }
}

impl EngineSource for Source {
    fn identity(&self) -> &str {
        &self.identity
    }

    fn engines_for(&self, language: &Language) -> Vec<Arc<dyn Engine>> {
        self.engines
            .iter()
            .filter(|engine| engine.languages().contains(language))
            .cloned()
            .collect()
    }
}

/// A repo with one Elixir file `a.ex`.
fn repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    fs::write(repo.path().join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    fs::write(repo.path().join("a.ex"), "defmodule A do\nend\n").unwrap();
    repo
}

/// A context for one run, supplying `sources` and, when given, pinning the cache to `cache`.
fn context(sources: Vec<Arc<dyn EngineSource>>, cache: Option<&Path>) -> Arc<RunContext> {
    let mut builder = RunContext::builder(TrustMode::Unenforced).engine_sources(sources);
    if let Some(cache) = cache {
        let layer = poly_config::parse_set(&format!("cache.dir = {:?}", cache.to_str().unwrap())).unwrap();
        builder = builder.overrides([layer]);
    }
    Arc::new(builder.build())
}

fn options(context: Option<Arc<RunContext>>, no_cache: bool) -> RunOptions {
    RunOptions {
        no_cache,
        jobs: Some(1),
        context,
        ..RunOptions::default()
    }
}

/// The titles of the toy engine's findings in a run, sorted: what a run's own source reported.
fn titles(run: &LintRun) -> Vec<String> {
    let mut found: Vec<String> = run
        .results
        .iter()
        .flat_map(|result| &result.diagnostics)
        .filter(|diagnostic| diagnostic.engine == ENGINE)
        .map(|diagnostic| diagnostic.title.clone())
        .collect();
    found.sort();
    found
}

/// A run of `root` with `options`, loading the config under the run's own context so its `--set`
/// overrides (the cache directory here) apply.
fn lint(root: &Path, options: RunOptions) -> LintRun {
    let config = match &options.context {
        Some(context) => {
            let _entered = Arc::clone(context).enter();
            Config::load(root).expect("load config")
        }
        None => Config::load(root).expect("load config"),
    };
    lint_run(&[root.to_path_buf()], &config, &options, false, false).expect("lint run")
}

#[derive(Debug)]
struct MissingCheck(&'static str);

impl Engine for MissingCheck {
    fn name(&self) -> &'static str {
        self.0
    }

    fn languages(&self) -> &'static [Language] {
        &[Language::Elixir]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            ..Capabilities::default()
        }
    }

    fn version(&self) -> &str {
        "1"
    }

    fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
        Some(self)
    }
}

impl PlanPolicy for MissingCheck {
    fn provides_language_lint(&self, _language: &Language, _cfg: &EngineConfig) -> bool {
        false
    }

    fn missing_tool(&self, _language: &Language, _cfg: &EngineConfig) -> Option<&'static str> {
        Some("helper-bin")
    }

    fn applies_to_path(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|name| name == "a.ex")
    }
}

fn missing_check_options() -> RunOptions {
    let engines: Vec<Arc<dyn Engine>> = vec![
        Arc::new(ToyCheck {
            title: "checked by the fallback",
            calls: Arc::new(AtomicUsize::new(0)),
        }),
        // The global selector recognizes `ruff`, but the built-in engine never serves Elixir.
        Arc::new(MissingCheck("ruff")),
        Arc::new(MissingCheck("another-check")),
    ];
    let mut opts = options(
        Some(context(vec![Arc::new(Source::new("missing-checks/1", engines))], None)),
        true,
    );
    opts.exclude = vec!["**/poly.toml".to_owned()];
    opts
}

#[test]
fn a_missing_shared_binary_only_degrades_the_engines_applicable_paths_once() {
    let repo = repo();
    fs::write(repo.path().join("excluded.ex"), "defmodule Excluded do\nend\n").unwrap();
    let run = lint(repo.path(), missing_check_options());

    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert_eq!(run.checked, 2);
    assert_eq!(titles(&run).len(), 2);
    assert_eq!(run.degraded.len(), 1, "{:?}", run.degraded);
    assert_eq!(run.degraded[0].tool, "helper-bin");
    let files: Vec<_> = run.degraded[0]
        .files
        .iter()
        .map(|path| path.file_name().unwrap())
        .collect();
    assert_eq!(files, ["a.ex"], "{:?}", run.degraded);
}

#[test]
fn an_explicitly_selected_engine_without_its_binary_checks_nothing() {
    let repo = repo();
    let mut opts = missing_check_options();
    opts.only = vec!["ruff".to_owned()];
    let run = lint(repo.path(), opts);

    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert_eq!(run.checked, 0, "{run:?}");
    assert_eq!(run.skipped.len(), 1, "{run:?}");
    assert!(run.skipped[0].reason.starts_with("no lint rules for"), "{run:?}");
}

/// Two runs of two repos, in two threads, each with its own source, released together: each run
/// reports only the engine its own source supplied.
#[test]
fn concurrent_runs_keep_their_own_engines() {
    let runs = [("host-a/1", "from a"), ("host-b/1", "from b")];
    let barrier = Arc::new(Barrier::new(runs.len()));
    let handles: Vec<_> = runs
        .into_iter()
        .map(|(identity, title)| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let calls = Arc::new(AtomicUsize::new(0));
                let engine: Arc<dyn Engine> = Arc::new(ToyCheck {
                    title,
                    calls: Arc::clone(&calls),
                });
                let repo = repo();
                let context = context(vec![Arc::new(Source::new(identity, vec![engine]))], None);
                barrier.wait();
                let run = lint(repo.path(), options(Some(context), true));
                (title, titles(&run), calls.load(Ordering::SeqCst))
            })
        })
        .collect();
    for handle in handles {
        let (title, found, calls) = handle.join().expect("run thread");
        assert_eq!(
            found,
            vec![title.to_owned()],
            "the run whose source reported `{title}` saw exactly its own engine"
        );
        assert_eq!(calls, 1, "the run ran its own engine once");
    }
}

/// A run without a context has no source engines: the control that proves the test above observed
/// the source's engine rather than a built-in that happens to report for Elixir.
#[test]
fn a_run_without_a_source_has_no_toy_finding() {
    let repo = repo();
    let run = lint(repo.path(), options(None, true));
    assert!(
        titles(&run).is_empty(),
        "no built-in engine reports {ENGINE} on Elixir: {:?}",
        titles(&run)
    );
}

/// Two sources returning an engine of the same name and version but different behaviour do not
/// share cache entries: the second source recomputes and its own finding is reported, while a
/// repeat of the first source is answered from its record.
#[test]
fn two_sources_with_one_engine_name_do_not_share_cache_entries() {
    let repo = repo();
    let cache = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = |title: &'static str| -> Arc<dyn Engine> {
        Arc::new(ToyCheck {
            title,
            calls: Arc::clone(&calls),
        })
    };

    let first = lint(
        repo.path(),
        options(
            Some(context(
                vec![Arc::new(Source::new("source-a/1", vec![engine("from a")]))],
                Some(cache.path()),
            )),
            false,
        ),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(titles(&first).contains(&"from a".to_owned()), "{:?}", titles(&first));

    let second = lint(
        repo.path(),
        options(
            Some(context(
                vec![Arc::new(Source::new("source-b/1", vec![engine("from b")]))],
                Some(cache.path()),
            )),
            false,
        ),
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a different source identity must invalidate the recorded entry"
    );
    assert_eq!(
        titles(&second),
        vec!["from b".to_owned()],
        "the second source's own finding, not the first's replayed"
    );

    let again = lint(
        repo.path(),
        options(
            Some(context(
                vec![Arc::new(Source::new("source-a/1", vec![engine("from a")]))],
                Some(cache.path()),
            )),
            false,
        ),
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the first source's own record still answers, so the cache is not simply disabled"
    );
    assert_eq!(titles(&again), vec!["from a".to_owned()]);
}

/// An engine that takes a built-in's name for the same language is refused at plan time, with a
/// message naming the engine, the language and the collision — never a silent override.
#[test]
fn a_source_engine_named_like_a_builtin_is_an_error() {
    let repo = tempfile::tempdir().unwrap();
    fs::write(repo.path().join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    fs::write(repo.path().join("a.toml"), "key = 1\n").unwrap();
    let engine: Arc<dyn Engine> = Arc::new(Named { name: "polyconfig" });
    let context = context(vec![Arc::new(Source::new("colliding/1", vec![engine]))], None);
    let error = lint_error(repo.path(), options(Some(context), true));
    assert!(
        error.contains("`polyconfig`") && error.contains("toml") && error.contains("collides"),
        "the error names the engine, its language and the collision: {error}"
    );
    assert!(
        error.contains("colliding/1") && error.contains("built-in"),
        "the error names the source and what already held the name: {error}"
    );
}

/// Two sources returning one name for a language collide with each other, not only with a built-in.
#[test]
fn two_sources_contributing_one_name_is_an_error() {
    let repo = tempfile::tempdir().unwrap();
    fs::write(repo.path().join("poly.toml"), "[workspace]\nroot = true\n").unwrap();
    fs::write(repo.path().join("a.ex"), "defmodule A do\nend\n").unwrap();
    let engine = |identity: &str| -> Arc<dyn EngineSource> {
        let engine: Arc<dyn Engine> = Arc::new(ToyCheck {
            title: "from a",
            calls: Arc::new(AtomicUsize::new(0)),
        });
        Arc::new(Source::new(identity, vec![engine]))
    };
    let context = context(vec![engine("first/1"), engine("second/1")], None);
    let error = lint_error(repo.path(), options(Some(context), true));
    assert!(
        error.contains("`toy-check`") && error.contains("`second/1`") && error.contains("`first/1`"),
        "the error names the engine and both sources: {error}"
    );
}

/// A source engine for a test, serving TOML under `name` and doing no work.
#[derive(Debug)]
struct Named {
    name: &'static str,
}

impl Engine for Named {
    fn name(&self) -> &'static str {
        self.name
    }

    fn languages(&self) -> &'static [Language] {
        const TOML: &[Language] = &[Language::Toml];
        TOML
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            ..Capabilities::default()
        }
    }

    fn version(&self) -> &str {
        "1"
    }
}

/// The error a run that is expected to fail refused.
fn lint_error(root: &Path, options: RunOptions) -> String {
    let context = options.context.clone().expect("a context");
    let _entered = context.enter();
    let config = Config::load(root).expect("load config");
    lint_run(&[root.to_path_buf()], &config, &options, false, false)
        .expect_err("the run must refuse a colliding engine")
        .to_string()
}

/// The `#[doc(hidden)]` project-engine test seam is gone: engines enter through the supported
/// per-run path only, so a second, unsupported registration cannot drift away from it.
#[test]
fn no_project_engine_test_seam_remains() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Spelled in two pieces so this file does not match its own scan.
    let seam = ["with_extra", "project_engines"].concat();
    let mut scanned = 0;
    let mut offenders = Vec::new();
    for dir in ["src", "tests"] {
        walk(&root.join(dir), &mut |path, source| {
            scanned += 1;
            if source.contains(&seam) {
                offenders.push(path.to_path_buf());
            }
        });
    }
    assert!(
        scanned > 20,
        "the scan inspected {scanned} files; it is not walking the crate"
    );
    assert!(
        offenders.is_empty(),
        "the removed project-engine test seam is still referenced in {offenders:?}"
    );
}

/// Call `check` with every `.rs` file under `dir` and its source text.
fn walk(dir: &Path, check: &mut impl FnMut(&Path, &str)) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, check);
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && let Ok(source) = fs::read_to_string(&path)
        {
            check(&path, &source);
        }
    }
}
