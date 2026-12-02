use super::*;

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
