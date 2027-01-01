use std::io::{Read, Write};
use std::net::TcpListener;

use sha2::{Digest, Sha256};

use super::super::net::hex;
use super::super::testserver::{Canned, Server};
use super::*;

fn serve(body: &'static [u8]) -> String {
    serve_as(body, "tool-1.0")
}

fn serve_as(body: &'static [u8], name: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.expect("accept");
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(body).expect("body");
        }
    });
    format!("http://{address}/{name}")
}

fn sha(body: &[u8]) -> String {
    hex(&Sha256::digest(body))
}

#[test]
fn a_verified_download_is_installed_executable_and_stamped() {
    let url = serve(b"#!/bin/sh\nexit 0\n");
    let asset = Asset {
        url,
        sha256: sha(b"#!/bin/sh\nexit 0\n"),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool-1.0");
    ensure(&path, &asset, ReleaseKind::Binary).expect("install");
    assert!(is_installed(&path, &asset));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o111,
            0o111
        );
    }
}

fn archive_asset(archive: Vec<u8>, name: &str, member: &str) -> Asset {
    let body: &'static [u8] = Box::leak(archive.into_boxed_slice());
    Asset {
        url: serve_as(body, name),
        sha256: sha(body),
        member: Some(member.to_owned()),
    }
}

#[test]
fn an_archive_installs_only_its_member_under_the_member_name() {
    let archive = archive::tar_gz(&[
        ("pkg/LICENSE", tar::EntryType::Regular, "license"),
        ("pkg/bin/tool", tar::EntryType::Regular, "#!/bin/sh\nexit 0\n"),
    ]);
    let asset = archive_asset(archive, "tool-1.0.tar.gz", "pkg/bin/tool");
    let dir = tempfile::tempdir().expect("tempdir");
    let version_dir = dir.path().join("1.0");
    let path = version_dir.join("tool");
    ensure(&path, &asset, ReleaseKind::Binary).expect("install");
    assert_eq!(std::fs::read(&path).expect("read"), b"#!/bin/sh\nexit 0\n");
    assert!(is_installed(&path, &asset));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).expect("meta").permissions().mode() & 0o111,
            0o111
        );
    }
    let mut left: Vec<_> = std::fs::read_dir(&version_dir)
        .expect("read_dir")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != ".install.lock")
        .collect();
    left.sort();
    assert_eq!(left, ["tool", "tool.sha256"], "no download or extraction files remain");
}

#[test]
fn a_dist_archive_is_installed_whole_with_its_layout_and_the_member_is_stamped() {
    let archive = archive::tar_gz(&[
        ("pkg/lib/cli.jar", tar::EntryType::Regular, "cli"),
        ("pkg/lib/dep.jar", tar::EntryType::Regular, "dep"),
        ("pkg/conf/log.properties", tar::EntryType::Regular, "log"),
    ]);
    let asset = archive_asset(archive, "dist-1.0.tar.gz", "pkg/lib/cli.jar");
    let dir = tempfile::tempdir().expect("tempdir");
    let version_dir = dir.path().join("1.0");
    let path = version_dir.join("dist/pkg/lib/cli.jar");
    std::fs::create_dir_all(version_dir.join("dist/stale")).expect("stale");
    ensure(&path, &asset, ReleaseKind::Dist).expect("install");
    assert!(is_installed(&path, &asset));
    assert_eq!(
        std::fs::read(version_dir.join("dist/pkg/lib/dep.jar")).expect("read"),
        b"dep"
    );
    assert_eq!(
        std::fs::read(version_dir.join("dist/pkg/conf/log.properties")).expect("read"),
        b"log"
    );
    assert!(!version_dir.join("dist/stale").exists(), "a previous tree is replaced");
    let mut left: Vec<_> = std::fs::read_dir(&version_dir)
        .expect("read_dir")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != ".install.lock")
        .collect();
    left.sort();
    assert_eq!(left, ["dist"], "no download or extraction directory remains");
}

#[test]
fn a_dist_archive_without_its_launcher_installs_nothing() {
    let archive = archive::tar_gz(&[("pkg/lib/other.jar", tar::EntryType::Regular, "x")]);
    let asset = archive_asset(archive, "dist-1.0.tar.gz", "pkg/lib/cli.jar");
    let dir = tempfile::tempdir().expect("tempdir");
    let version_dir = dir.path().join("1.0");
    let path = version_dir.join("dist/pkg/lib/cli.jar");
    let error = ensure(&path, &asset, ReleaseKind::Dist).expect_err("no launcher");
    assert!(error.to_string().contains("no file `pkg/lib/cli.jar`"), "{error:#}");
    assert!(!version_dir.join("dist").exists());
}

#[test]
fn a_dist_destination_keeps_the_member_path_and_needs_a_safe_member() {
    let asset = |member: Option<&str>| Asset {
        url: "https://example.invalid/pmd.zip".to_owned(),
        sha256: String::new(),
        member: member.map(str::to_owned),
    };
    let path = destination("pmd", "7.0.0", &asset(Some("pmd-bin/lib/cli.jar")), ReleaseKind::Dist).expect("dest");
    assert!(
        path.ends_with("tools/pmd/7.0.0/dist/pmd-bin/lib/cli.jar"),
        "{}",
        path.display()
    );
    assert!(destination("pmd", "7.0.0", &asset(None), ReleaseKind::Dist).is_err());
    assert!(destination("pmd", "7.0.0", &asset(Some("../cli.jar")), ReleaseKind::Dist).is_err());
}

#[test]
fn the_cache_file_of_an_archive_asset_is_named_after_the_member() {
    let asset = Asset {
        url: "https://example.invalid/helm-v4.tar.gz".to_owned(),
        sha256: String::new(),
        member: Some("linux-amd64/helm".to_owned()),
    };
    let path = destination("helm", "4.0.0", &asset, ReleaseKind::Binary).expect("destination");
    assert!(path.ends_with("tools/helm/4.0.0/helm"), "{}", path.display());
}

#[test]
fn a_download_that_names_no_file_or_a_hostile_version_has_no_destination() {
    let asset = |url: &str| Asset {
        url: url.to_owned(),
        sha256: String::new(),
        member: None,
    };
    for url in [
        "https://example.invalid/dl/",
        "https://example.invalid/..",
        "https://example.invalid/.",
    ] {
        let error = destination("helm", "4.0.0", &asset(url), ReleaseKind::Binary).expect_err(url);
        assert!(error.to_string().contains("does not name a file"), "{url}: {error:#}");
    }
    assert!(
        destination(
            "helm",
            "../x",
            &asset("https://example.invalid/helm"),
            ReleaseKind::Binary
        )
        .is_err()
    );
    assert!(
        destination(
            "helm",
            "4.0.0",
            &asset("https://example.invalid/helm"),
            ReleaseKind::Binary
        )
        .is_ok()
    );
}

#[test]
fn an_archive_missing_its_member_installs_nothing() {
    let archive = archive::tar_gz(&[("other", tar::EntryType::Regular, "x")]);
    let asset = archive_asset(archive, "tool-1.0.tar.gz", "tool");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    let error = ensure(&path, &asset, ReleaseKind::Binary).expect_err("no member");
    assert!(format!("{error:#}").contains("no member"), "{error:#}");
    assert!(!path.exists());
    assert!(!is_installed(&path, &asset));
}

#[test]
fn an_archive_with_an_unknown_extension_is_refused() {
    let archive = archive::tar_gz(&[("tool", tar::EntryType::Regular, "x")]);
    let asset = archive_asset(archive, "tool-1.0.tar.xz", "tool");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    let error = ensure(&path, &asset, ReleaseKind::Binary).expect_err("unknown format");
    assert!(format!("{error:#}").contains("not a .tar.gz"), "{error:#}");
    assert!(!path.exists());
}

#[test]
fn a_tampered_archive_is_refused_before_it_is_opened() {
    let archive = archive::tar_gz(&[("tool", tar::EntryType::Regular, "x")]);
    let mut asset = archive_asset(archive, "tool-1.0.tar.gz", "tool");
    asset.sha256 = sha(b"what was pinned");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    let error = ensure(&path, &asset, ReleaseKind::Binary).expect_err("digest mismatch");
    assert!(error.to_string().contains("refusing to install"), "{error:#}");
    assert!(!path.exists());
}

#[test]
fn a_digest_mismatch_installs_nothing() {
    let url = serve(b"not what was pinned");
    let asset = Asset {
        url,
        sha256: sha(b"what was pinned"),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool-1.0");
    let error = ensure(&path, &asset, ReleaseKind::Binary).expect_err("must refuse");
    assert!(error.to_string().contains("refusing to install"), "{error:#}");
    assert!(!path.exists(), "a mismatched download must not be left behind");
    assert!(!is_installed(&path, &asset));
}

#[test]
fn an_installed_tool_is_not_downloaded_again() {
    let body: &'static [u8] = b"payload";
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    record_stamp(&path, &asset.sha256).expect("stamp");
    ensure(&path, &asset, ReleaseKind::Binary).expect("already installed, so no network is needed");
}

#[test]
fn a_legacy_bare_digest_stamp_is_upgraded_in_place_without_a_download() {
    let body: &'static [u8] = b"payload";
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    std::fs::write(stamp(&path), &asset.sha256).expect("legacy stamp");
    assert!(!is_installed(&path, &asset));
    ensure_when(true, &path, &asset, ReleaseKind::Binary).expect("upgraded, so no network is needed");
    assert!(is_installed(&path, &asset));
    assert!(
        std::fs::read_to_string(stamp(&path))
            .expect("stamp")
            .starts_with("sha256=")
    );
}

#[test]
fn a_legacy_stamp_over_different_bytes_is_not_an_install() {
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(b"pinned"),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, b"swapped").expect("write");
    std::fs::write(stamp(&path), &asset.sha256).expect("legacy stamp");
    let error = ensure_when(true, &path, &asset, ReleaseKind::Binary).expect_err("hash differs");
    assert!(error.to_string().contains("offline mode"), "{error:#}");
}

#[cfg(unix)]
#[test]
fn a_group_writable_directory_is_repaired_in_place_when_the_contents_verify() {
    use std::os::unix::fs::PermissionsExt;
    let body: &'static [u8] = b"payload";
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    record_stamp(&path, &asset.sha256).expect("stamp");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).expect("chmod");
    assert!(!is_installed(&path, &asset));
    ensure_when(true, &path, &asset, ReleaseKind::Binary).expect("repaired without a download");
    let mode = std::fs::metadata(dir.path()).expect("meta").permissions().mode();
    assert_eq!(mode & 0o022, 0, "{mode:o}");
    assert!(is_installed(&path, &asset));
}

#[cfg(unix)]
#[test]
fn a_group_writable_directory_with_swapped_contents_is_not_trusted() {
    use std::os::unix::fs::PermissionsExt;
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(b"pinned"),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, b"swapped").expect("write");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).expect("chmod");
    assert!(ensure_when(true, &path, &asset, ReleaseKind::Binary).is_err());
}

#[test]
fn offline_refuses_a_missing_install_without_touching_the_network() {
    let asset = Asset {
        url: "http://127.0.0.1:1/never-requested".to_owned(),
        sha256: sha(b"x"),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sub").join("tool");
    let error = ensure_when(true, &path, &asset, ReleaseKind::Binary).expect_err("offline must refuse");
    assert!(error.to_string().contains("offline mode"), "{error:#}");
    assert!(!path.parent().unwrap().exists(), "nothing may be created offline");
}

#[test]
fn offline_still_accepts_an_installed_tool() {
    let body: &'static [u8] = b"payload";
    let asset = Asset {
        url: "http://127.0.0.1:1/x".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    record_stamp(&path, &asset.sha256).expect("stamp");
    ensure_when(true, &path, &asset, ReleaseKind::Binary).expect("installed tools need no network");
}

fn quick_http() -> Http {
    http_with_stall(std::time::Duration::from_millis(300))
}

fn http_with_stall(stall: std::time::Duration) -> Http {
    use super::super::net::Policy;
    use super::super::unit::Retry;
    let policy = Policy {
        retry: Retry::new(3, 0, 0),
        connect: std::time::Duration::from_secs(2),
        stall,
        request: stall * 2,
        download: std::time::Duration::from_secs(5).max(stall),
        max_retry_after: std::time::Duration::from_secs(30),
    };
    Http::with(policy, std::sync::Arc::new(|_| {}))
}

fn payload_asset(server: &Server, body: &[u8]) -> Asset {
    Asset {
        url: server.url("/tool-1.0"),
        sha256: sha(body),
        member: None,
    }
}

#[test]
fn a_503_during_the_download_is_retried_and_the_install_completes() {
    let body = b"#!/bin/sh\nexit 0\n";
    let server = Server::start(vec![(
        "/tool-1.0",
        vec![Canned::new(503, "busy"), Canned::ok(body.to_vec())],
    )]);
    let asset = payload_asset(&server, body);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    ensure_with(&quick_http(), false, &path, &asset, ReleaseKind::Binary).expect("recovers");
    assert!(is_installed(&path, &asset));
    assert_eq!(server.hits("/tool-1.0"), 2);
}

#[test]
fn a_transfer_cut_short_is_retried_from_the_start() {
    let body = b"complete payload";
    let server = Server::start(vec![(
        "/tool-1.0",
        vec![Canned::ok(body.to_vec()).truncated(), Canned::ok(body.to_vec())],
    )]);
    let asset = payload_asset(&server, body);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    ensure_with(&quick_http(), false, &path, &asset, ReleaseKind::Binary).expect("second attempt completes");
    assert_eq!(std::fs::read(&path).expect("read"), body);
    assert_eq!(server.hits("/tool-1.0"), 2);
}

#[test]
fn a_stalled_download_times_out_and_installs_nothing() {
    let server = Server::start(vec![(
        "/tool-1.0",
        vec![Canned::ok(b"late".to_vec()).delayed(std::time::Duration::from_secs(2))],
    )]);
    let asset = payload_asset(&server, b"late");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    let started = std::time::Instant::now();
    let error = ensure_with(&quick_http(), false, &path, &asset, ReleaseKind::Binary).expect_err("stalls");
    assert!(format!("{error:#}").contains("timed out"), "{error:#}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert!(!path.exists());
}

#[test]
fn a_corrupt_download_is_refused_once_with_both_digests_and_leaves_nothing() {
    let server = Server::start(vec![("/tool-1.0", vec![Canned::ok(b"corrupted".to_vec())])]);
    let asset = payload_asset(&server, b"what upstream published");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    let error = ensure_with(&quick_http(), false, &path, &asset, ReleaseKind::Binary).expect_err("mismatch");
    let text = format!("{error:#}");
    assert!(
        text.contains(&sha(b"corrupted")) && text.contains(&asset.sha256),
        "{text}"
    );
    assert!(text.contains("re-published"), "{text}");
    assert_eq!(
        server.hits("/tool-1.0"),
        1,
        "a digest mismatch is not a transient failure"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read_dir")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name != ".install.lock")
        .collect();
    assert!(
        leftovers.is_empty(),
        "the bad file must not stay in the cache: {leftovers:?}"
    );
}

#[test]
fn a_file_without_a_stamp_is_adopted_only_under_the_install_lock() {
    let body = b"payload";
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    let held = lock_install(dir.path()).expect("lock");
    std::thread::scope(|scope| {
        let adopting = scope.spawn(|| ensure_when(true, &path, &asset, ReleaseKind::Binary));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            !stamp(&path).exists(),
            "the installer holding the lock writes the stamp"
        );
        drop(held);
        adopting.join().expect("join").expect("adopts");
    });
    assert!(is_installed(&path, &asset));
}

/// The digest pinned for an archive is not the digest of the member extracted from it.
#[test]
fn an_archive_install_finished_while_waiting_for_the_lock_is_accepted() {
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable.tar.gz".to_owned(),
        sha256: sha(b"the archive"),
        member: Some("tool".to_owned()),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, b"the member").expect("write");
    let held = lock_install(dir.path()).expect("lock");
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| ensure_when(true, &path, &asset, ReleaseKind::Binary));
        std::thread::sleep(std::time::Duration::from_millis(100));
        record_stamp(&path, &asset.sha256).expect("stamp");
        drop(held);
        waiting.join().expect("join").expect("accepts the finished install");
    });
    assert!(is_installed(&path, &asset));
}

#[test]
fn concurrent_installs_of_one_tool_download_it_once() {
    let body = b"shared payload";
    let server = Server::start(vec![(
        "/tool-1.0",
        vec![Canned::ok(body.to_vec()).delayed(std::time::Duration::from_millis(150))],
    )]);
    let asset = payload_asset(&server, body);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("1.0").join("tool");
    // A retried download would count as a second one, so a busy machine must not look like a stall.
    let http = || http_with_stall(std::time::Duration::from_secs(30));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                ensure_with(&http(), false, &path, &asset, ReleaseKind::Binary).expect("installs");
            });
        }
    });
    assert!(is_installed(&path, &asset));
    assert_eq!(
        server.hits("/tool-1.0"),
        1,
        "the later installers find the first one's result"
    );
}

fn installed(body: &'static [u8]) -> (tempfile::TempDir, PathBuf, Asset) {
    let asset = Asset {
        url: "http://127.0.0.1:1/unreachable".to_owned(),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool");
    std::fs::write(&path, body).expect("write");
    record_stamp(&path, &asset.sha256).expect("stamp");
    (dir, path, asset)
}

#[test]
fn a_stamp_that_is_only_a_digest_does_not_vouch_for_a_file() {
    let (_dir, path, asset) = installed(b"payload");
    assert!(is_installed(&path, &asset));
    std::fs::write(stamp(&path), format!("{}\n", asset.sha256)).expect("plant");
    assert!(
        !is_installed(&path, &asset),
        "a planted binary with a bare digest stamp"
    );
}

#[test]
fn replacing_the_binary_invalidates_its_stamp() {
    let (_dir, path, asset) = installed(b"payload");
    std::fs::write(&path, b"longer payload").expect("swap");
    assert!(!is_installed(&path, &asset), "different size");
    let (_dir, path, asset) = installed(b"payload");
    let file = std::fs::OpenOptions::new().write(true).open(&path).expect("open");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .expect("set mtime");
    assert!(!is_installed(&path, &asset), "same size, different mtime");
}

#[cfg(unix)]
#[test]
fn a_writable_cache_directory_is_never_trusted_and_is_reinstalled_into() {
    use std::os::unix::fs::PermissionsExt;
    let body: &'static [u8] = b"#!/bin/sh\nexit 0\n";
    let url = serve(body);
    let asset = Asset {
        url,
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tool-1.0");
    std::fs::write(&path, b"planted").expect("plant");
    record_stamp(&path, &asset.sha256).expect("stamp");
    assert!(is_installed(&path, &asset));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).expect("chmod");
    assert!(!is_installed(&path, &asset), "world-writable directory");
    ensure(&path, &asset, ReleaseKind::Binary).expect("reinstall");
    assert_eq!(
        std::fs::read(&path).expect("read"),
        body,
        "the planted file was replaced"
    );
    assert_eq!(
        std::fs::metadata(dir.path()).expect("meta").permissions().mode() & 0o777,
        0o700
    );
    assert!(is_installed(&path, &asset));
}

#[cfg(unix)]
#[test]
fn new_cache_directories_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let body: &'static [u8] = b"payload";
    let asset = Asset {
        url: serve(body),
        sha256: sha(body),
        member: None,
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tools").join("tool").join("1.0").join("tool-1.0");
    ensure(&path, &asset, ReleaseKind::Binary).expect("install");
    for directory in [path.parent().unwrap(), path.parent().unwrap().parent().unwrap()] {
        let mode = std::fs::metadata(directory).expect("meta").permissions().mode();
        assert_eq!(mode & 0o077, 0, "{}: {mode:o}", directory.display());
    }
}

#[test]
fn platform_key_matches_the_catalog_spelling() {
    let key = platform();
    assert!(key.contains('-'), "{key}");
    assert!(!key.starts_with("macos"), "the catalog says darwin: {key}");
}
