use super::*;

const PLATFORM: &str = "test-platform";

/// A `.tar.zst` holding `files`, as the pack publishes one.
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *content).unwrap();
        }
        builder.finish().unwrap();
    }
    zstd::encode_all(tar_bytes.as_slice(), 0).unwrap()
}

fn digests_for(bytes: &[u8]) -> GrammarDigests {
    GrammarDigests::parse(&format!(
        r#"{{"schema_version":1,"pack_version":"9.9.9","platforms":{{"{PLATFORM}":{{"sha256":"{}","size":{}}}}}}}"#,
        sha256_hex(bytes),
        bytes.len()
    ))
    .unwrap()
}

fn layout(dir: &tempfile::TempDir) -> Layout {
    Layout {
        libs: dir.path().join("v9.9.9").join("libs"),
    }
}

#[test]
fn a_locked_archive_installs_its_libraries_and_a_marker() {
    let bytes = archive(&[
        ("libs/libtree_sitter_go.so", b"go"),
        ("libtree_sitter_rust.so", b"rust"),
        ("README.md", b"not a library"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);

    let imported = import_into(&layout, &digests_for(&bytes), PLATFORM, &bytes).unwrap();

    assert_eq!(
        imported,
        Imported {
            platform: PLATFORM.into(),
            libraries: 2
        }
    );
    assert_eq!(fs::read(layout.libs.join("libtree_sitter_go.so")).unwrap(), b"go");
    assert_eq!(fs::read(layout.libs.join("libtree_sitter_rust.so")).unwrap(), b"rust");
    assert!(!layout.libs.join("README.md").exists());
    let marker: Marker = serde_json::from_str(&fs::read_to_string(layout.marker()).unwrap()).unwrap();
    assert_eq!(marker.sha256, sha256_hex(&bytes));
}

#[test]
fn a_tampered_archive_installs_nothing() {
    let bytes = archive(&[("libtree_sitter_go.so", b"go")]);
    let digests = digests_for(&bytes);
    let tampered = archive(&[("libtree_sitter_go.so", b"evil")]);
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);

    let error = import_into(&layout, &digests, PLATFORM, &tampered).unwrap_err();

    assert!(
        matches!(error, ImportError::Untrusted(TrustError::Mismatch { .. })),
        "{error}"
    );
    assert!(!layout.libs.exists(), "a refused archive must not touch the cache");
    assert!(!layout.marker().exists());
}

#[test]
fn a_platform_without_a_digest_is_refused() {
    let bytes = archive(&[("libtree_sitter_go.so", b"go")]);
    let dir = tempfile::tempdir().unwrap();
    let error = import_into(&layout(&dir), &digests_for(&bytes), "other", &bytes).unwrap_err();
    assert!(
        matches!(error, ImportError::Untrusted(TrustError::NoPlatform(_))),
        "{error}"
    );
}

#[test]
fn a_locked_archive_that_is_not_zstd_is_an_archive_error() {
    let junk = b"not an archive".to_vec();
    let dir = tempfile::tempdir().unwrap();
    let error = import_into(&layout(&dir), &digests_for(&junk), PLATFORM, &junk).unwrap_err();
    assert!(matches!(error, ImportError::Archive(_)), "{error}");
}

#[test]
fn a_locked_archive_without_libraries_is_empty() {
    let bytes = archive(&[("notes.txt", b"x")]);
    let dir = tempfile::tempdir().unwrap();
    let error = import_into(&layout(&dir), &digests_for(&bytes), PLATFORM, &bytes).unwrap_err();
    assert!(matches!(error, ImportError::Empty), "{error}");
}

#[test]
fn a_refused_cached_manifest_is_dropped_so_the_marker_decides() {
    let bytes = archive(&[("libtree_sitter_go.so", b"go")]);
    let digests = digests_for(&bytes);
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    fs::create_dir_all(&layout.libs).unwrap();
    fs::write(
        layout.manifest(),
        format!(
            r#"{{"version":"9.9.9","platforms":{{"{PLATFORM}":{{"sha256":"{}"}}}}}}"#,
            "0".repeat(64)
        ),
    )
    .unwrap();

    import_into(&layout, &digests, PLATFORM, &bytes).unwrap();

    assert!(!layout.manifest().exists());
    let marker = fs::read_to_string(layout.marker()).unwrap();
    assert_eq!(digests.standing(PLATFORM, None, Some(&marker)), Standing::Trusted);
}

#[test]
fn library_names_are_the_packs_file_names() {
    for name in ["libtree_sitter_go.so", "libtree_sitter_go.dylib", "tree_sitter_go.dll"] {
        assert!(is_grammar_library(name), "{name}");
    }
    for name in ["parsers.json", "libother.so", "libtree_sitter_go", "tree_sitter_go.txt"] {
        assert!(!is_grammar_library(name), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn the_libs_directory_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let bytes = archive(&[("libtree_sitter_go.so", b"go")]);
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(&dir);
    import_into(&layout, &digests_for(&bytes), PLATFORM, &bytes).unwrap();
    assert_eq!(fs::metadata(&layout.libs).unwrap().permissions().mode() & 0o777, 0o700);
}
