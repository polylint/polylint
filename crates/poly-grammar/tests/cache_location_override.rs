//! `POLY_GRAMMAR_CACHE` places the pack's cache, and a pre-seeded cache is what an offline run reads.
//!
//! Alone in its binary: the pack's cache directory is process-global, and this test sets the environment first.
// Environment setup needs `unsafe` in edition 2024; each file holds one test, so nothing races it.
#![allow(unsafe_code)]

use std::path::Path;

use poly_grammar::GrammarError;

#[test]
fn the_override_owns_every_write_and_a_seeded_cache_serves_offline_runs() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary, run before anything reads the environment.
    unsafe {
        std::env::set_var("POLY_GRAMMAR_CACHE", cache.path());
        std::env::set_var("POLY_CACHE_HOME", home.path());
    }
    poly_config::network::set_offline(true);

    poly_grammar::prepare().expect("prepare");

    let root = cache.path().canonicalize().unwrap();
    let libs = tree_sitter_language_pack::cache_dir().unwrap();
    assert!(
        Path::new(&libs).starts_with(&root),
        "{libs} is outside {}",
        root.display()
    );
    assert_eq!(
        std::fs::read_dir(home.path()).unwrap().count(),
        0,
        "nothing is written under POLY_CACHE_HOME when POLY_GRAMMAR_CACHE is set"
    );

    // Offline and not cached: refused without any download attempt.
    assert_eq!(
        poly_grammar::try_language("zig").err(),
        Some(GrammarError::NotCached("zig".into()))
    );

    // A grammar present in the configured directory is one the pack counts as installed.
    std::fs::create_dir_all(&libs).unwrap();
    let file = if cfg!(windows) {
        "tree_sitter_zig.dll"
    } else if cfg!(target_os = "macos") {
        "libtree_sitter_zig.dylib"
    } else {
        "libtree_sitter_zig.so"
    };
    std::fs::write(Path::new(&libs).join(file), b"seeded").unwrap();
    assert!(tree_sitter_language_pack::downloaded_languages().contains(&"zig".to_owned()));
}
