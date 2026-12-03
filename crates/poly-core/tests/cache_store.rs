//! A run keeps its results in the [`CacheStore`] the caller supplies in [`RunOptions::cache_store`]:
//! the same results as the on-disk cache, nothing written under the cache directory, and a run that
//! survives a store that cannot be written.
#![cfg(feature = "engine-python")]

use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use poly_cache::{CacheKey, CacheStore, LocalFastPath, MemoryStore, Namespace};
use poly_core::{Config, RunOptions};

/// A store that answers no `get` and fails every `put`, counting both.
#[derive(Debug, Default)]
struct FailingStore {
    gets: AtomicUsize,
    puts: AtomicUsize,
}

impl CacheStore for FailingStore {
    fn get(&self, _ns: Namespace, _key: &CacheKey) -> Option<Vec<u8>> {
        self.gets.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn put(&self, _ns: Namespace, _key: &CacheKey, _bytes: &[u8]) -> anyhow::Result<()> {
        self.puts.fetch_add(1, Ordering::Relaxed);
        anyhow::bail!("the store is unreachable")
    }

    fn local(&self) -> Option<&LocalFastPath> {
        None
    }
}

/// A project with a file that needs formatting and linting, and the config naming `cache` as its cache.
fn project(cache: &Path) -> (tempfile::TempDir, PathBuf, Config) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join(".git")).expect("checkout");
    let file = dir.path().join("main.py");
    std::fs::write(&file, "import os\nx   =    1\n").expect("write");
    let mut config = Config {
        cache_dir: Some(cache.to_path_buf()),
        // Grammar lookups would write under the cache home this test asserts stays empty (ADR 0097).
        rules_builtin_pack: false,
        ..Config::default()
    };
    config.engines.insert(
        "quality".into(),
        poly_config::v2::EngineTable {
            enabled: Some(false),
            ..Default::default()
        },
    );
    (dir, file, config)
}

/// Lint and format-check `file`, returning what both reported as text and checking each judged it.
fn run(file: &Path, config: &Config, store: Option<Arc<dyn CacheStore>>) -> (String, String) {
    let opts = RunOptions {
        explicit_config: true,
        cache_store: store,
        ..RunOptions::default()
    };
    let paths = [file.to_path_buf()];
    let lint = poly_core::lint_run(&paths, config, &opts, false, false).expect("lint");
    assert_eq!(lint.checked, 1, "the lint run must check the file: {:?}", lint.skipped);
    let fmt = poly_core::format_run(&paths, config, &opts, false, false).expect("fmt");
    assert_eq!(fmt.checked, 1, "the fmt run must check the file: {:?}", fmt.skipped);
    assert!(
        fmt.results.iter().any(|result| result.changed),
        "the fixture must need formatting for the results to say anything"
    );
    (format!("{:?}", lint.results), format!("{:?}", fmt.results))
}

/// Replace each finding fingerprint's hex with a placeholder.
///
/// A fingerprint hashes the path relative to the run root (ADR 0087); the two projects live in
/// different temp directories by design, so their fingerprints are expected to differ.
fn scrub_fingerprints(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("poly1:") {
        let (before, after) = rest.split_at(at + "poly1:".len());
        out.push_str(before);
        out.push_str("<hex>");
        let hex_len = after
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_hexdigit())
            .map(|(index, _)| index)
            .last()
            .map_or(0, |index| index + 1);
        rest = &after[hex_len..];
    }
    out.push_str(rest);
    out
}

#[test]
fn a_memory_store_gives_the_results_of_the_local_store_and_writes_no_cache_directory() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let local_root = scratch.path().join("local");
    let memory_root = scratch.path().join("memory");
    let (_local_project, local_file, local_config) = project(&local_root);
    let (_memory_project, memory_file, memory_config) = project(&memory_root);

    let local = run(&local_file, &local_config, None);
    assert!(local_root.exists(), "control: the local store writes its directory");

    let store = Arc::new(MemoryStore::default());
    let first = run(&memory_file, &memory_config, Some(store.clone()));
    let stored = store.len();
    let second = run(&memory_file, &memory_config, Some(store.clone()));

    // The two projects differ by their temp directory, which the results spell out. A path the
    // `Debug` renderer escaped (`C:\\dir`) does not contain the `display()` text (`C:\dir`), so
    // both forms are replaced.
    let strip = |text: &str, root: &Path| {
        let plain = root.display().to_string();
        let escaped = format!("{root:?}").trim_matches('"').to_string();
        scrub_fingerprints(&text.replace(&plain, "<root>").replace(&escaped, "<root>"))
    };
    let local_root_of_project = local_file.parent().expect("parent");
    let memory_root_of_project = memory_file.parent().expect("parent");
    assert_eq!(
        (
            strip(&local.0, local_root_of_project),
            strip(&local.1, local_root_of_project)
        ),
        (
            strip(&first.0, memory_root_of_project),
            strip(&first.1, memory_root_of_project)
        ),
        "the memory store changes no result"
    );
    assert_eq!(
        first, second,
        "a run answered from the store reports what the first did"
    );
    assert_eq!(store.len(), stored, "the second run finds its entries");
    assert!(
        !memory_root.exists(),
        "a run with a custom store creates no cache directory"
    );
}

#[test]
fn a_store_that_always_fails_degrades_to_no_cache() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let (_project, file, config) = project(&scratch.path().join("cache"));

    let uncached = {
        let opts = RunOptions {
            no_cache: true,
            ..RunOptions::default()
        };
        let paths = [file.clone()];
        let fmt = poly_core::format_run(&paths, &config, &opts, false, false).expect("fmt");
        format!("{:?}", fmt.results)
    };

    let store = Arc::new(FailingStore::default());
    let (_, formatted) = run(&file, &config, Some(store.clone()));
    assert_eq!(formatted, uncached, "a failing store changes no result");
    assert!(store.gets.load(Ordering::Relaxed) > 0, "the run must consult the store");
}

#[test]
fn no_cache_bypasses_a_supplied_store() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let (_project, file, config) = project(&scratch.path().join("cache"));
    let store = Arc::new(FailingStore::default());
    let opts = RunOptions {
        no_cache: true,
        cache_store: Some(store.clone()),
        ..RunOptions::default()
    };
    poly_core::format_run(std::slice::from_ref(&file), &config, &opts, false, false).expect("fmt");
    assert_eq!(
        store.gets.load(Ordering::Relaxed),
        0,
        "--no-cache never consults a supplied store"
    );

    let opts = RunOptions {
        cache_store: Some(store.clone()),
        ..RunOptions::default()
    };
    poly_core::format_run(&[file], &config, &opts, false, false).expect("fmt");
    assert!(
        store.gets.load(Ordering::Relaxed) > 0,
        "control: without --no-cache the same store is consulted"
    );
}
