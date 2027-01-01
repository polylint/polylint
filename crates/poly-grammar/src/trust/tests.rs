use super::*;

fn digests() -> GrammarDigests {
    GrammarDigests::parse(&format!(
        r#"{{"schema_version":1,"pack_version":"9.9.9","platforms":{{
            "linux-x86_64":{{"sha256":"{}","size":10}},
            "macos-arm64":{{"sha256":"{}","size":20}}}}}}"#,
        "a".repeat(64),
        "b".repeat(64)
    ))
    .unwrap()
}

fn manifest(version: &str, platform: &str, sha: &str) -> String {
    format!(
        r#"{{"version":"{version}","platforms":{{"{platform}":{{"url":"u","sha256":"{sha}","size":1}}}},"languages":{{}},"groups":{{}}}}"#
    )
}

fn marker(platform: &str, sha: &str) -> String {
    serde_json::to_string(&Marker {
        platform: platform.into(),
        sha256: sha.into(),
    })
    .unwrap()
}

#[test]
fn the_embedded_digests_are_readable_and_well_formed() {
    let digests = GrammarDigests::embedded().unwrap();
    assert!(!digests.platforms.is_empty());
    for (platform, bundle) in &digests.platforms {
        assert_eq!(bundle.sha256.len(), 64, "{platform}");
        assert!(bundle.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{platform}");
        assert!(bundle.size > 0, "{platform}");
    }
}

#[test]
fn embedded_lock_matches_the_locked_pack() {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    // Cargo.lock can hold more than one copy (a dependency may pull another release); poly-grammar uses
    // the workspace requirement, the highest version resolved in the lock.
    let mut versions: Vec<u32> = Vec::new();
    let mut lines = lock.lines();
    let version = loop {
        match lines.next() {
            Some("name = \"tree-sitter-language-pack\"") => {
                let raw = lines.next().unwrap().trim_start_matches("version = ").trim_matches('"');
                let parts: Vec<u32> = raw.split('.').filter_map(|part| part.parse().ok()).collect();
                if parts.len() == 3 {
                    versions.push(parts[0] * 1_000_000 + parts[1] * 1_000 + parts[2]);
                }
                if versions.len() > 1 {
                    // Keep scanning for another copy.
                }
            }
            Some(_) => {}
            None if versions.is_empty() => panic!("tree-sitter-language-pack is not in Cargo.lock"),
            None => {
                let max = versions.into_iter().max().unwrap();
                break format!("{}.{}.{}", max / 1_000_000, (max / 1_000) % 1_000, max % 1_000);
            }
        }
    };
    assert_eq!(
        GrammarDigests::embedded().unwrap().pack_version,
        version,
        "run `mise run grammars:digests` after upgrading tree-sitter-language-pack"
    );
}

#[test]
fn this_host_has_an_embedded_digest() {
    assert!(GrammarDigests::embedded().unwrap().bundle(&platform_key()).is_ok());
}

#[test]
fn a_newer_schema_is_refused() {
    let json = r#"{"schema_version":2,"pack_version":"1","platforms":{}}"#;
    assert!(matches!(GrammarDigests::parse(json), Err(TrustError::Unreadable(_))));
}

#[test]
fn an_archive_is_verified_against_its_platform_digest() {
    let digests = digests();
    assert_eq!(digests.verify_archive("linux-x86_64", &"a".repeat(64)), Ok(()));
    assert_eq!(digests.verify_archive("linux-x86_64", &"A".repeat(64)), Ok(()));
    assert!(matches!(
        digests.verify_archive("linux-x86_64", &"b".repeat(64)),
        Err(TrustError::Mismatch { .. })
    ));
    assert_eq!(
        digests.verify_archive("windows-x86_64", &"a".repeat(64)),
        Err(TrustError::NoPlatform("windows-x86_64".into()))
    );
}

#[test]
fn a_manifest_must_name_the_embedded_version_and_digest() {
    let digests = digests();
    let ok = ManifestView::parse(&manifest("9.9.9", "linux-x86_64", &"a".repeat(64))).unwrap();
    assert_eq!(digests.verify_manifest("linux-x86_64", &ok), Ok(()));

    let other_version = ManifestView::parse(&manifest("9.9.8", "linux-x86_64", &"a".repeat(64))).unwrap();
    assert!(matches!(
        digests.verify_manifest("linux-x86_64", &other_version),
        Err(TrustError::WrongVersion { .. })
    ));

    let swapped = ManifestView::parse(&manifest("9.9.9", "linux-x86_64", &"c".repeat(64))).unwrap();
    assert!(matches!(
        digests.verify_manifest("linux-x86_64", &swapped),
        Err(TrustError::Mismatch { .. })
    ));

    assert_eq!(
        digests.verify_manifest("macos-arm64", &ok),
        Err(TrustError::NotListed("macos-arm64".into()))
    );
}

#[test]
fn a_manifest_that_is_not_the_packs_layout_is_rejected() {
    assert!(matches!(ManifestView::parse("{}"), Err(TrustError::BadManifest(_))));
    assert!(matches!(ManifestView::parse("nope"), Err(TrustError::BadManifest(_))));
}

#[test]
fn a_cache_with_a_matching_manifest_is_trusted() {
    let text = manifest("9.9.9", "linux-x86_64", &"a".repeat(64));
    assert_eq!(digests().standing("linux-x86_64", Some(&text), None), Standing::Trusted);
}

#[test]
fn a_tampered_manifest_is_untrusted_even_beside_a_good_marker() {
    let text = manifest("9.9.9", "linux-x86_64", &"c".repeat(64));
    let good_marker = marker("linux-x86_64", &"a".repeat(64));
    let standing = digests().standing("linux-x86_64", Some(&text), Some(&good_marker));
    assert!(
        matches!(standing, Standing::Untrusted(TrustError::Mismatch { .. })),
        "{standing:?}"
    );
}

#[test]
fn an_unreadable_manifest_is_untrusted() {
    let standing = digests().standing("linux-x86_64", Some("{"), None);
    assert!(
        matches!(standing, Standing::Untrusted(TrustError::BadManifest(_))),
        "{standing:?}"
    );
}

#[test]
fn an_import_marker_stands_in_for_a_missing_manifest() {
    let digests = digests();
    assert_eq!(
        digests.standing("linux-x86_64", None, Some(&marker("linux-x86_64", &"a".repeat(64)))),
        Standing::Trusted
    );
    assert!(matches!(
        digests.standing("linux-x86_64", None, Some(&marker("linux-x86_64", &"c".repeat(64)))),
        Standing::Untrusted(TrustError::Mismatch { .. })
    ));
    assert!(matches!(
        digests.standing("linux-x86_64", None, Some(&marker("macos-arm64", &"b".repeat(64)))),
        Standing::Untrusted(_)
    ));
    assert!(matches!(
        digests.standing("linux-x86_64", None, Some("garbage")),
        Standing::Untrusted(_)
    ));
}

#[test]
fn a_cache_with_no_record_is_unrecorded() {
    assert_eq!(digests().standing("linux-x86_64", None, None), Standing::Unrecorded);
}
