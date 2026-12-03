use super::*;
use std::cell::RefCell;

#[test]
fn a_cached_grammar_is_judged_before_its_library_is_loaded() {
    let calls = RefCell::new(Vec::new());
    let state = inspect_with(
        true,
        true,
        || {
            calls.borrow_mut().push("load");
            true
        },
        || {
            calls.borrow_mut().push("gate");
            Ok(())
        },
    );
    assert_eq!(state, GrammarState::Installed);
    assert_eq!(
        *calls.borrow(),
        ["gate", "load"],
        "the gate must decide before the load"
    );
}

#[test]
fn a_cached_grammar_the_gate_refuses_is_untrusted_and_never_loaded() {
    let state = inspect_with(
        true,
        true,
        || panic!("a library the gate refuses must never be loaded"),
        || Err(GateError::Untrusted("the cached manifest names another archive".into())),
    );
    assert_eq!(
        state,
        GrammarState::Untrusted("the cached manifest names another archive".into())
    );
    assert!(!state.usable());
}

#[test]
fn a_grammar_outside_the_cache_never_reaches_the_gate() {
    // Outside the download cache the loader can only reach a compiled-in grammar or one in the
    // build's own library directory, so `trust` is never consulted.
    let gated = RefCell::new(false);
    let state = inspect_with(
        true,
        false,
        || true,
        || {
            *gated.borrow_mut() = true;
            Ok(())
        },
    );
    assert_eq!(state, GrammarState::Bundled);
    assert!(!*gated.borrow(), "a bundled grammar needs no gate");
    assert_eq!(inspect_with(true, false, || false, || Ok(())), GrammarState::Missing);
}

#[test]
fn an_unknown_name_is_not_probed() {
    let state = inspect_with(
        false,
        true,
        || panic!("an unknown name has no library to probe"),
        || panic!("an unknown name needs no gate"),
    );
    assert_eq!(state, GrammarState::Unknown);
}

#[test]
fn a_cached_grammar_that_passes_the_gate_without_a_library_is_missing() {
    assert_eq!(
        inspect_with(true, true, || false, || Ok(())),
        GrammarState::Missing,
        "a verified cache with no library for this grammar still has to be downloaded"
    );
}

#[test]
fn a_name_the_pack_does_not_know_is_unknown() {
    let got = status(&["definitely-not-a-grammar".to_owned()]);
    assert_eq!(got[0].state, GrammarState::Unknown);
    assert!(!got[0].state.usable());
}

#[test]
fn only_bundled_and_installed_grammars_are_usable() {
    assert!(GrammarState::Bundled.usable());
    assert!(GrammarState::Installed.usable());
    for state in [
        GrammarState::Unknown,
        GrammarState::Missing,
        GrammarState::Untrusted("x".into()),
        GrammarState::Failed("x".into()),
    ] {
        assert!(!state.usable(), "{state:?}");
    }
}

#[test]
fn labels_and_details_are_the_reported_words() {
    assert_eq!(GrammarState::Installed.label(), "installed");
    assert_eq!(GrammarState::Untrusted("why".into()).label(), "untrusted");
    assert_eq!(GrammarState::Untrusted("why".into()).detail(), Some("why"));
    assert_eq!(GrammarState::Failed("503".into()).detail(), Some("503"));
    assert_eq!(GrammarState::Missing.detail(), None);
}

#[test]
fn offline_sync_downloads_nothing_and_reports_the_state() {
    let got = sync(&["definitely-not-a-grammar".to_owned()], true);
    assert_eq!(got[0].state, GrammarState::Unknown);
}
