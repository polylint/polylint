//! The `.editorconfig` chain is memoised per directory until the run boundary forgets it.
//!
//! Alone in its binary: the memo is process-global and every `host_hooks::run_context` call clears
//! it, so a test running in parallel in the unit-test binary could drop it between the two reads.

use poly_engine_api::host_hooks::editorconfig::{Indent, forget, indent_for};

#[test]
fn the_chain_is_memoised_per_directory_until_forgotten() {
    let repo = tempfile::tempdir().expect("tempdir");
    let config = repo.path().join(".editorconfig");
    std::fs::write(&config, "[*.sh]\nindent_style = tab\n").expect("write config");
    let path = repo.path().join("run.sh");

    assert_eq!(indent_for(&path), Some(Indent::Tabs));
    std::fs::write(&config, "[*.sh]\nindent_style = space\nindent_size = 2\n").expect("rewrite config");
    assert_eq!(
        indent_for(&path),
        Some(Indent::Tabs),
        "the memo holds until a run forgets it"
    );
    forget();
    assert_eq!(indent_for(&path), Some(Indent::Spaces(2)));
}
