//! What a request's write and fix flags do to the tree, and what an injected tool executor sees.

mod common;

use std::sync::{Arc, Mutex};

use polylint_sdk::{FormatRequest, LintRequest, Linter, ToolExecutor, ToolInvocation, ToolKind, ToolOutput, TrustMode};

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

#[test]
fn a_write_run_rewrites_the_file() {
    let dir = common::python_project();
    let path = dir.path().join("src/unformatted.py");
    let run = linter()
        .format(FormatRequest::new(["src"]).root(dir.path()).write(true).no_cache(true))
        .expect("a format run that writes");
    assert!(
        run.results.iter().any(|result| result.changed),
        "the fixture file is one the formatter changes"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the rewritten fixture"),
        "x = 1\n",
        "the write reached the file"
    );
}

#[test]
fn a_fix_run_applies_the_edit() {
    let dir = common::project(&[("src/unused.py", "import os\n\nvalue = 1\n")]);
    let path = dir.path().join("src/unused.py");
    linter()
        .lint(LintRequest::new(["src"]).root(dir.path()).fix(true).no_cache(true))
        .expect("a lint run that fixes");
    let fixed = std::fs::read_to_string(&path).expect("the fixed fixture");
    assert!(
        !fixed.contains("import os"),
        "the unused import is removed in place: {fixed:?}"
    );
    assert!(fixed.contains("value = 1"), "the rest of the file is kept: {fixed:?}");
}

/// A tool executor that records the calls and answers them itself, so no process starts.
#[derive(Debug, Default)]
struct Recording {
    calls: Mutex<Vec<(ToolKind, String)>>,
}

impl Recording {
    fn calls(&self) -> Vec<(ToolKind, String)> {
        self.calls.lock().expect("the recording lock").clone()
    }
}

impl ToolExecutor for Recording {
    fn run(&self, call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        self.calls
            .lock()
            .expect("the recording lock")
            .push((call.kind, call.tool.clone()));
        Ok(match call.kind {
            // A probe answers as an installed tool would, so the run plans for it.
            ToolKind::Probe => ToolOutput::exited(0, b"rustfmt 1.100.0-stable\n".to_vec(), Vec::new()),
            // Every real call is answered without starting anything.
            ToolKind::PerFile | ToolKind::Unit => {
                ToolOutput::exited(1, Vec::new(), b"refused by the test executor\n".to_vec())
            }
        })
    }
}

#[test]
fn an_injected_executor_receives_the_tool_calls() {
    let dir = common::project(&[("src/lib.rs", "fn  main( ){}\n")]);
    let path = dir.path().join("src/lib.rs");
    let executor = Arc::new(Recording::default());
    let run = Linter::builder(TrustMode::Unenforced)
        .offline(true)
        .tool_executor(Arc::clone(&executor) as Arc<dyn ToolExecutor>)
        .build()
        .format(FormatRequest::new(["src"]).root(dir.path()).no_cache(true))
        .expect("the run itself succeeds");

    let calls = executor.calls();
    assert!(
        calls
            .iter()
            .any(|(kind, tool)| *kind == ToolKind::PerFile && tool == "rustfmt"),
        "the per-file call went through the executor: {calls:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the fixture"),
        "fn  main( ){}\n",
        "the tool never ran, so nothing was formatted"
    );
    assert_eq!(run.errors.len(), 1, "the refused tool is reported: {:?}", run.errors);
    assert!(
        run.errors[0].path.ends_with("src/lib.rs"),
        "the failure names the file: {:?}",
        run.errors[0]
    );
}

/// An explicit config outside the root is identified by its content, on lint and format alike.
#[test]
fn an_explicit_config_has_a_concrete_fingerprint() {
    let dir = common::project(&[("src/app.py", "x = 1\n")]);
    let hash = |policy: &str, overrides: &[&str]| {
        let shared = common::project(&[("trusted.toml", policy)]);
        let config = shared.path().join("trusted.toml");
        let run = linter()
            .lint(
                LintRequest::new(["src"])
                    .root(dir.path())
                    .config(&config)
                    .overrides(overrides.iter().copied())
                    .no_cache(true),
            )
            .expect("a lint run with an explicit config");
        let formatted = linter()
            .format(
                FormatRequest::new(["src"])
                    .root(dir.path())
                    .config(&config)
                    .overrides(overrides.iter().copied())
                    .no_cache(true),
            )
            .expect("a format run with an explicit config");
        assert_eq!(run.configs.len(), 1, "{:?}", run.configs);
        assert_eq!(run.configs, formatted.configs);
        run.configs[0].hash.clone()
    };

    let policy = "[defaults]\nline_length = 97\n";
    let first = hash(policy, &[]);
    assert_ne!(first, "unresolved");
    assert_eq!(first, hash(policy, &[]), "the same policy in another directory");
    assert_ne!(first, hash("[defaults]\nline_length = 98\n", &[]), "a changed policy");
    assert_ne!(first, hash(policy, &["defaults.line_length=98"]), "a changed override");
}
