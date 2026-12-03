//! A grammar cache another user owns is refused, not used.
// Environment setup needs `unsafe` in edition 2024; the file holds one test, so nothing races it.
#![allow(unsafe_code)]
#![cfg(unix)]

#[test]
fn a_foreign_owned_grammar_cache_is_refused() {
    if rustix::process::geteuid().is_root() || !std::path::Path::new("/usr").is_dir() {
        return;
    }
    // SAFETY: the only test in this binary, run before anything reads the environment.
    unsafe { std::env::set_var("POLY_GRAMMAR_CACHE", "/usr") };

    let error = poly_grammar::prepare().unwrap_err().to_string();
    assert!(error.contains("refusing the grammar cache /usr"), "{error}");

    let lookup = poly_grammar::try_language("python").unwrap_err().to_string();
    assert!(lookup.contains("refusing the grammar cache"), "{lookup}");
}
