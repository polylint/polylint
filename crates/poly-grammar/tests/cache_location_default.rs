//! With no `POLY_GRAMMAR_CACHE`, grammars are cached under poly's cache home.
//!
//! Alone in its binary: the pack's cache directory is process-global.
// Environment setup needs `unsafe` in edition 2024; each file holds one test, so nothing races it.
#![allow(unsafe_code)]

#[test]
fn the_default_cache_is_grammars_in_the_cache_home() {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary, run before anything reads the environment.
    unsafe {
        std::env::remove_var("POLY_GRAMMAR_CACHE");
        std::env::set_var("POLY_CACHE_HOME", home.path());
    }

    poly_grammar::prepare().expect("prepare");

    let expected = home.path().canonicalize().unwrap().join("grammars");
    let libs = poly_grammar::cache_dir().unwrap();
    assert!(
        libs.starts_with(&expected),
        "{} is not under {}",
        libs.display(),
        expected.display()
    );
    assert!(expected.is_dir(), "the grammar cache root is created");
}
