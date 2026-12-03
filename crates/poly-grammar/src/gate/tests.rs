use super::*;
use crate::trust::Marker;

fn layout(dir: &tempfile::TempDir) -> Layout {
    let libs = dir.path().join("v1").join("libs");
    fs::create_dir_all(&libs).unwrap();
    Layout { libs }
}

fn embedded_sha() -> String {
    GrammarDigests::embedded()
        .unwrap()
        .bundle(&platform_key())
        .unwrap()
        .sha256
        .clone()
}

fn manifest_with(sha: &str) -> String {
    let digests = GrammarDigests::embedded().unwrap();
    format!(
        r#"{{"version":"{}","platforms":{{"{}":{{"url":"u","sha256":"{sha}","size":1}}}},"languages":{{}},"groups":{{}}}}"#,
        digests.pack_version,
        platform_key()
    )
}

fn view_with(sha: &str) -> ManifestView {
    ManifestView::parse(&manifest_with(sha)).unwrap()
}

fn never(_: &Layout, _: &GrammarDigests) -> Result<ManifestView, String> {
    panic!("the gate must not fetch");
}

#[test]
fn a_cached_manifest_with_the_embedded_digest_passes_without_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    fs::write(layout.manifest(), manifest_with(&embedded_sha())).unwrap();
    assert_eq!(check(&layout, false, never), Ok(()));
    assert_eq!(check(&layout, true, never), Ok(()));
}

#[test]
fn a_cached_manifest_with_another_digest_is_refused_and_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    fs::write(layout.manifest(), manifest_with(&"0".repeat(64))).unwrap();
    for online in [false, true] {
        let error = check(&layout, online, never).unwrap_err();
        assert!(
            matches!(&error, GateError::Untrusted(reason) if reason.contains("embeds")),
            "{error:?}"
        );
    }
}

#[test]
fn an_empty_cache_offline_is_refused_with_the_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let error = check(&layout(&dir), false, never).unwrap_err();
    assert!(
        matches!(&error, GateError::Untrusted(reason) if reason.contains("poly components import")),
        "{error:?}"
    );
}

#[test]
fn an_empty_cache_online_fetches_and_accepts_the_embedded_digest() {
    let dir = tempfile::tempdir().unwrap();
    let result = check(&layout(&dir), true, |_, _| Ok(view_with(&embedded_sha())));
    assert_eq!(result, Ok(()));
}

#[test]
fn a_fetched_manifest_with_another_digest_is_refused_and_not_left_behind() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    let result = check(&layout, true, |layout, _| {
        fs::write(layout.manifest(), "cached by the pack").unwrap();
        Ok(view_with(&"0".repeat(64)))
    });
    assert!(matches!(result, Err(GateError::Untrusted(_))), "{result:?}");
    assert!(!layout.manifest().exists(), "a refused manifest must not stay cached");
}

#[test]
fn a_failed_fetch_is_unavailable_not_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let result = check(&layout(&dir), true, |_, _| Err("connection refused".into()));
    assert_eq!(result, Err(GateError::Unavailable("connection refused".into())));
}

#[test]
fn an_import_marker_carries_an_offline_cache() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    let marker = Marker {
        platform: platform_key(),
        sha256: embedded_sha(),
    };
    fs::write(layout.marker(), serde_json::to_string(&marker).unwrap()).unwrap();
    assert_eq!(check(&layout, false, never), Ok(()));
}
