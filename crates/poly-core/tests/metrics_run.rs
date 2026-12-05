//! `poly_core::metrics_run`: every function of a file is listed, an unchanged file is served from
//! the result cache, and the document holds to its committed schema (ADR 0093).
//! One test per concern; the cache lives in a directory of the test's own.
#![cfg(feature = "engine-quality")]

use std::path::{Path, PathBuf};

use poly_core::report::{MetricsDocument, metrics_document_schema};
use poly_core::{Config, RunOptions, metrics_run};

const GO: &str = "package main\n\nfunc tiny(a int) int {\n\treturn a\n}\n\nfunc branchy(a, b int) int {\n\tif a > 0 && b > 0 {\n\t\treturn 1\n\t}\n\treturn 0\n}\n";

fn options() -> RunOptions {
    RunOptions {
        explicit_config: true,
        ..RunOptions::default()
    }
}

struct Project {
    _root: tempfile::TempDir,
    dir: PathBuf,
    config: Config,
}

fn project() -> Project {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("project");
    std::fs::create_dir_all(dir.join(".git")).expect("checkout");
    std::fs::write(dir.join("main.go"), GO).expect("write go");
    std::fs::write(dir.join("data.json"), "{\n  \"a\": 1\n}\n").expect("write json");
    std::fs::write(dir.join("blob.go"), [0u8, 159, 146, 150, 0, 0]).expect("write binary");
    let config = Config {
        cache_dir: Some(root.path().join("cache")),
        ..Config::default()
    };
    Project {
        _root: root,
        dir,
        config,
    }
}

fn stored_measurements(cache: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cache.join("results").join("lint")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect()
}

#[test]
fn lists_every_function_and_gives_a_modelless_file_lines_only() {
    let project = project();
    let run = metrics_run(std::slice::from_ref(&project.dir), &project.config, &options()).expect("run");

    let names: Vec<_> = run.files.iter().map(|file| file.path.file_name().unwrap()).collect();
    assert_eq!(
        names,
        ["data.json", "main.go"],
        "sorted by path, the binary file left out"
    );
    let go = &run.files[1];
    assert_eq!(go.language, "go");
    let symbols = go.measured.symbols.as_ref().expect("go has symbols");
    let listed: Vec<_> = symbols
        .iter()
        .map(|symbol| (symbol.name.as_str(), symbol.params, symbol.cyclomatic))
        .collect();
    assert_eq!(listed, [("tiny", Some(1), Some(1)), ("branchy", Some(2), Some(3))]);
    assert_eq!(run.files[0].measured.symbols, None, "json has no structural model");
    assert_eq!(run.files[0].measured.lines, 3);

    assert_eq!(run.skipped.len(), 1, "{:?}", run.skipped);
    assert!(run.skipped[0].path.ends_with("blob.go"));
    assert!(run.errors.is_empty());
}

#[test]
fn a_class_body_is_not_listed_as_an_anonymous_function() {
    let project = project();
    std::fs::write(project.dir.join("A.java"), "class A {\n    void f() {}\n}\n").expect("write java");

    let run = metrics_run(std::slice::from_ref(&project.dir), &project.config, &options()).expect("run");

    let java = run
        .files
        .iter()
        .find(|file| file.path.ends_with("A.java"))
        .expect("java file");
    let symbols = java.measured.symbols.as_ref().expect("java has symbols");
    let names: Vec<&str> = symbols.iter().map(|symbol| symbol.name.as_str()).collect();
    assert!(names.contains(&"f"), "the method is measured: {names:?}");
    assert!(
        !names.contains(&"<anonymous>"),
        "a class body is a nesting boundary, not a symbol: {names:?}"
    );
}

#[test]
fn a_relative_path_is_resolved_against_run_options_root() {
    let project = project();
    let mut options = options();
    options.root = Some(project.dir.clone());

    let run = metrics_run(&[PathBuf::from(".")], &project.config, &options).expect("run");

    let paths: Vec<_> = run.files.iter().map(|file| file.path.clone()).collect();
    assert!(
        paths.contains(&PathBuf::from("main.go")),
        "the rooted project is measured and reported relative to it: {paths:?}"
    );
    assert!(paths.iter().all(|path| path.is_relative()), "{paths:?}");
}

#[test]
fn an_unchanged_file_is_served_from_the_result_cache() {
    let project = project();
    let cache = project.config.cache_dir.clone().expect("cache dir");
    let paths = std::slice::from_ref(&project.dir);
    let first = metrics_run(paths, &project.config, &options()).expect("first run");
    let stored = stored_measurements(&cache);
    assert_eq!(stored.len(), 2, "one entry per measured file: {stored:?}");

    // Replace every stored measurement; only a run that reads the cache can show the marker.
    for entry in &stored {
        std::fs::write(entry, r#"{"lines":999}"#).expect("overwrite entry");
    }
    let second = metrics_run(paths, &project.config, &options()).expect("second run");
    assert!(second.files.iter().all(|file| file.measured.lines == 999), "{second:?}");

    std::fs::write(project.dir.join("main.go"), "package main\n").expect("edit");
    let third = metrics_run(paths, &project.config, &options()).expect("third run");
    let go = third.files.iter().find(|file| file.path.ends_with("main.go")).unwrap();
    assert_eq!(go.measured.lines, 1, "a changed file is measured again");
    assert_ne!(first.files[1].measured, go.measured);
}

#[test]
fn no_cache_measures_every_time() {
    let project = project();
    let cache = project.config.cache_dir.clone().expect("cache dir");
    let options = RunOptions {
        no_cache: true,
        ..options()
    };
    metrics_run(std::slice::from_ref(&project.dir), &project.config, &options).expect("run");
    assert!(stored_measurements(&cache).is_empty());
}

#[test]
fn the_document_holds_to_the_committed_schema() {
    let project = project();
    let run = metrics_run(std::slice::from_ref(&project.dir), &project.config, &options()).expect("run");
    let document = serde_json::to_value(MetricsDocument::from(run)).expect("serialize");
    let validator = jsonschema::options()
        .build(&metrics_document_schema())
        .expect("the schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(&document)
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{document:#}");
    assert_eq!(document["schema_version"], 1);
    assert!(document["files"][1]["symbols"][0]["span"]["start_line"].is_u64());
}

#[test]
fn the_schema_rejects_a_document_that_breaks_the_shape() {
    let validator = jsonschema::options()
        .build(&metrics_document_schema())
        .expect("the schema compiles");
    for broken in [
        serde_json::json!({"poly_version": "1", "files": []}),
        serde_json::json!({"schema_version": 1, "poly_version": "1", "files": [{"path": "a", "language": "go"}]}),
        serde_json::json!({"schema_version": 1, "poly_version": "1", "files": [], "extra": 1}),
        serde_json::json!({"schema_version": 1, "poly_version": "1", "files": [{"path": "a", "language": "go", "lines": 1,
            "symbols": [{"name": "f", "kind": "method", "lines": 1,
                "span": {"start_line": 1, "start_col": 1, "end_line": 1, "end_col": 1}}]}]}),
    ] {
        assert!(!validator.is_valid(&broken), "{broken}");
    }
}

/// The same path named twice is one file with one record, not two identical entries.
#[test]
fn naming_a_file_twice_measures_it_once() {
    let project = project();
    let named = [project.dir.join("main.go"), project.dir.join("main.go")];
    let run = metrics_run(&named, &project.config, &options()).expect("run");
    let main: Vec<_> = run
        .files
        .iter()
        .filter(|entry| entry.path.ends_with("main.go"))
        .collect();
    assert_eq!(main.len(), 1, "one record per file: {:?}", run.files);
}

/// An explicitly named file discovery cannot identify is reported as a skip, not silently dropped.
#[test]
fn an_unidentified_explicit_file_is_a_skip() {
    let project = project();
    let odd = project.dir.join("notes.unknownext");
    std::fs::write(&odd, "not a language\n").expect("write odd");
    let run = metrics_run(std::slice::from_ref(&odd), &project.config, &options()).expect("run");
    assert!(
        run.skipped.iter().any(|skip| skip.path == odd),
        "the named file must be accounted for: {:?}",
        run.skipped
    );
}

/// A directory the walk cannot read leaves files unmeasured, so the run reports it instead of a
/// document that looks complete.
#[cfg(unix)]
#[test]
fn an_unreadable_directory_fails_the_run() {
    use std::os::unix::fs::PermissionsExt;

    let project = project();
    let locked = project.dir.join("locked");
    std::fs::create_dir(&locked).expect("mkdir");
    std::fs::write(locked.join("a.go"), GO).expect("write nested go");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    let run = metrics_run(std::slice::from_ref(&project.dir), &project.config, &options());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore chmod");

    let run = run.expect("the run itself returns");
    assert!(
        run.errors
            .iter()
            .any(|error| locked.starts_with(&error.path) || error.path.starts_with(&locked)),
        "the unreadable directory must be reported: {:?}",
        run.errors
    );
}

/// Nested-config discovery walks the tree once and hands discovery the record to replay, so a
/// directory the scan could not read is reported only if the replay carries its walk errors over.
#[cfg(unix)]
#[test]
fn the_config_scan_snapshot_replays_its_walk_errors() {
    use std::os::unix::fs::PermissionsExt;

    let project = project();
    let locked = project.dir.join("locked-scan");
    std::fs::create_dir(&locked).expect("mkdir");
    std::fs::write(locked.join("a.go"), GO).expect("write nested go");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");

    // Not `explicit_config`, so the config set scans the tree and discovery replays its snapshot.
    let run = metrics_run(
        std::slice::from_ref(&project.dir),
        &project.config,
        &RunOptions::default(),
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore chmod");

    let run = run.expect("the run itself returns");
    assert!(
        run.errors
            .iter()
            .any(|error| error.path == project.dir || error.path.starts_with(&locked)),
        "the scan's walk error must reach the run: {:?}",
        run.errors
    );
    assert!(
        run.files.iter().any(|file| file.path.ends_with("main.go")),
        "the replay still measures the readable files: {:?}",
        run.files
    );
}
