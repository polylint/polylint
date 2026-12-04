//! `RunOptions::events`: a sink observes the run and never participates. It hears one start/finish
//! pair per phase, exactly one outcome per discovered file, the findings that survived suppression,
//! and a degraded tool; a run without a sink behaves exactly as before.
#![cfg(feature = "engine-python")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use poly_core::report::LintDocument;
use poly_core::{Config, FileOutcome, Phase, PhaseEvent, RunEvents, RunOptions};

/// The sink under test: it records what it was told, in the order it was told, and changes nothing.
#[derive(Debug, Default)]
struct Recorder {
    phases: Mutex<Vec<Phase>>,
    finished: Mutex<Vec<Phase>>,
    files: Mutex<Vec<(PathBuf, String)>>,
    diagnostics: Mutex<Vec<(PathBuf, Vec<Option<String>>)>>,
    degraded: Mutex<Vec<String>>,
}

impl RunEvents for Recorder {
    fn phase(&self, phase: Phase, event: PhaseEvent) {
        match event {
            PhaseEvent::Started => self.phases.lock().unwrap().push(phase),
            PhaseEvent::Finished(_) => self.finished.lock().unwrap().push(phase),
        }
    }

    fn file_done(&self, file: &Path, outcome: FileOutcome<'_>) {
        let label = match outcome {
            FileOutcome::Checked => "checked".to_owned(),
            FileOutcome::Uncached => "uncached".to_owned(),
            FileOutcome::Cached => "cached".to_owned(),
            FileOutcome::Skipped(reason) => format!("skipped: {reason}"),
            FileOutcome::Errored => "errored".to_owned(),
        };
        self.files.lock().unwrap().push((file.to_path_buf(), label));
    }

    fn diagnostics(&self, file: &Path, found: &[poly_core::Diagnostic]) {
        let codes = found.iter().map(|diagnostic| diagnostic.code.clone()).collect();
        self.diagnostics.lock().unwrap().push((file.to_path_buf(), codes));
    }

    fn degraded(&self, tool: &poly_core::DegradedTool) {
        self.degraded.lock().unwrap().push(tool.tool.clone());
    }
}

fn options(recorder: Option<Arc<Recorder>>) -> RunOptions {
    RunOptions {
        explicit_config: true,
        jobs: Some(1),
        events: recorder.map(|recorder| recorder as Arc<dyn RunEvents>),
        ..RunOptions::default()
    }
}

/// A project with a file ruff finds something in, one it finds nothing in, and one no backend has
/// lint rules for. `main.py`'s unused import is suppressed in-source.
fn project() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("project");
    std::fs::create_dir_all(dir.join(".git")).expect("checkout");
    std::fs::write(
        dir.join("main.py"),
        "import os  # poly: allow[F401] re-exported for the package\nx = 1\n",
    )
    .expect("write main");
    std::fs::write(dir.join("clean.py"), "y = 2\n").expect("write clean");
    std::fs::write(dir.join("notes.zig"), "// nothing here\n").expect("write unmatched");
    (root, dir)
}

#[test]
fn every_discovered_file_reports_once_and_each_phase_reports_a_pair() {
    let (_root, dir) = project();
    let recorder = Arc::new(Recorder::default());
    let run = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(Some(Arc::clone(&recorder))),
        false,
        false,
    )
    .expect("lint");

    let files = recorder.files.lock().unwrap().clone();
    let mut paths: Vec<PathBuf> = files.iter().map(|(path, _)| path.clone()).collect();
    paths.sort();
    let mut expected = vec![dir.join("clean.py"), dir.join("main.py"), dir.join("notes.zig")];
    expected.sort();
    assert_eq!(paths, expected, "one outcome per discovered file: {files:?}");

    // The counts agree with the run's own account, which is what a host streams against. A file
    // checked without a cache lookup reports `uncached` but is still checked.
    let checked = files
        .iter()
        .filter(|(_, outcome)| outcome == "checked" || outcome == "uncached")
        .count();
    let skipped = files
        .iter()
        .filter(|(_, outcome)| outcome.starts_with("skipped"))
        .count();
    assert_eq!(checked, run.checked, "checked: {files:?}");
    assert_eq!(skipped, run.skipped.len(), "skipped: {files:?}");

    // A start and a finish for every phase, in order.
    let started = recorder.phases.lock().unwrap().clone();
    let finished = recorder.finished.lock().unwrap().clone();
    assert_eq!(started, [Phase::Planning, Phase::Linting, Phase::Reporting]);
    assert_eq!(finished, started, "every phase that started also finished");
}

#[test]
fn a_suppressed_finding_is_not_streamed() {
    let (_root, dir) = project();
    let recorder = Arc::new(Recorder::default());
    let run = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(Some(Arc::clone(&recorder))),
        false,
        false,
    )
    .expect("lint");

    assert!(
        run.suppressed
            .iter()
            .any(|suppressed| suppressed.path.ends_with("main.py")),
        "control: the directive suppresses a finding the run reports: {:?}",
        run.suppressed
    );
    let streamed = recorder.diagnostics.lock().unwrap().clone();
    let main: Vec<Option<String>> = streamed
        .iter()
        .filter(|(path, _)| path.ends_with("main.py"))
        .flat_map(|(_, codes)| codes.iter().cloned())
        .collect();
    assert!(
        main.iter().all(|code| code.as_deref() != Some("F401")),
        "a suppressed finding never reaches a sink: {streamed:?}"
    );
    assert!(
        main.iter().any(|code| code.as_deref() == Some("I001")),
        "control: an unsuppressed finding in the same file does reach it: {streamed:?}"
    );
}

#[test]
fn a_run_without_a_sink_reports_the_same_results() {
    let (_root, dir) = project();
    let observed = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(Some(Arc::new(Recorder::default()))),
        false,
        false,
    )
    .expect("lint with a sink");
    let quiet = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(None),
        false,
        false,
    )
    .expect("lint without a sink");
    assert_eq!(format!("{:?}", observed.results), format!("{:?}", quiet.results));
    assert_eq!(observed.checked, quiet.checked);
}

#[test]
fn timings_are_per_run_and_only_when_asked_for() {
    let (_root, dir) = project();
    let mut with_timings = options(None);
    with_timings.timings = true;
    let run = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &with_timings,
        false,
        false,
    )
    .expect("lint");
    let timings = run.timings.expect("a run that asked for timings carries them");
    assert!(
        timings.phases.iter().any(|phase| phase.phase == "per-file loop"),
        "the run's own phases: {timings:?}"
    );
    assert!(
        timings.engines.iter().any(|engine| engine.engine == "ruff"),
        "the engines the run called: {timings:?}"
    );

    let quiet = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(None),
        false,
        false,
    )
    .expect("lint");
    assert!(quiet.timings.is_none(), "no request, no report");
}

#[test]
fn concurrent_runs_report_only_their_own_timings() {
    let (_first_root, first) = project();
    let (_second_root, second) = project();
    let run = |dir: PathBuf| {
        std::thread::spawn(move || {
            let mut opts = options(None);
            opts.timings = true;
            let run =
                poly_core::lint_run(std::slice::from_ref(&dir), &Config::default(), &opts, false, false).expect("lint");
            (dir, run.timings.expect("timings"))
        })
    };
    let (a, b) = (run(first), run(second));
    for (dir, timings) in [a.join().expect("join"), b.join().expect("join")] {
        assert!(!timings.engines.is_empty(), "{dir:?} ran no engine: {timings:?}");
        for engine in &timings.engines {
            assert!(
                engine.max_file.starts_with(&dir),
                "{:?} recorded a call on {} outside {dir:?}",
                engine.engine,
                engine.max_file.display()
            );
        }
    }
}

#[test]
fn the_document_carries_timings_only_when_the_run_collected_them() {
    let (_root, dir) = project();
    let mut opts = options(None);
    opts.timings = true;
    let run = poly_core::lint_run(std::slice::from_ref(&dir), &Config::default(), &opts, false, false).expect("lint");
    let with = serde_json::to_string(&LintDocument::from_run(&run)).expect("serialize");
    assert!(with.contains("\"timings\""), "{with}");

    let quiet = poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(None),
        false,
        false,
    )
    .expect("lint");
    let without = serde_json::to_string(&LintDocument::from_run(&quiet)).expect("serialize");
    assert!(
        !without.contains("\"timings\""),
        "an unasked run is unchanged: {without}"
    );
}

#[test]
fn an_engine_call_is_its_own_span() {
    use tracing::span::Attributes;
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    /// Keeps the fields of every `engine` span the run opens.
    #[derive(Default)]
    struct EngineSpans(Mutex<Vec<String>>);

    struct Fields(Vec<String>);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }
    }

    struct EngineLayer(Arc<EngineSpans>);

    impl<S: tracing::Subscriber> Layer<S> for EngineLayer {
        fn on_new_span(&self, attrs: &Attributes<'_>, _id: &tracing::span::Id, _ctx: Context<'_, S>) {
            if attrs.metadata().name() != "engine" {
                return;
            }
            let mut fields = Fields(Vec::new());
            attrs.record(&mut fields);
            self.0.0.lock().unwrap().push(fields.0.join(" "));
        }
    }

    let spans = Arc::new(EngineSpans::default());
    let subscriber = tracing_subscriber::registry().with(EngineLayer(Arc::clone(&spans)));
    let (_root, dir) = project();
    // The runner lints on its own rayon pool, so the dispatcher has to be the process default:
    // a thread-local one would be invisible to those workers.
    tracing::subscriber::set_global_default(subscriber).expect("no other test installs a subscriber");
    poly_core::lint_run(
        std::slice::from_ref(&dir),
        &Config::default(),
        &options(None),
        false,
        false,
    )
    .expect("lint");

    let recorded = spans.0.lock().unwrap().clone();
    assert!(
        recorded.iter().any(|fields| fields.contains("engine=\"ruff\"")
            && fields.contains("language=python")
            && fields.contains("main.py")),
        "an engine span names the engine, the language and the file: {recorded:?}"
    );
}
