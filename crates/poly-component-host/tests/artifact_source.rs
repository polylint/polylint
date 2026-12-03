//! A pluggable [`ArtifactSource`]: archives come from a directory, never from the network, and
//! the lock still decides what is accepted. Every lock URL here is unreachable, so a test that
//! installs proves no request was made.

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use alef_component_runtime::{
    COMPONENT_ABI_VERSION, COMPONENT_MANIFEST_SCHEMA, ComponentError, ComponentIdentity, ComponentLibrary,
    ComponentManifest,
};
use poly_component_host::{
    ArtifactRequest, ArtifactSource, Availability, CacheCheck, ComponentHost, DirSource, HostOptions, OfflineSource,
    UnavailableKind,
};
use sha2::{Digest, Sha256};

const TARGET: &str = "test-target";
const ID: &str = "demo-component";
const LIBRARY: &[u8] = b"native library bytes";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn append(builder: &mut tar::Builder<flate2::write::GzEncoder<&mut Vec<u8>>>, path: &str, content: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, path, Cursor::new(content)).unwrap();
}

/// An unsigned component archive on disk and the lock that names it.
fn archive(dir: &Path) -> String {
    let identity = ComponentIdentity {
        crate_name: "c".into(),
        component: ID.into(),
        version: "1.2.3".into(),
        target: TARGET.into(),
        feature_hash: "11".repeat(32),
        contract_hash: "22".repeat(32),
    };
    let manifest = ComponentManifest {
        schema_version: COMPONENT_MANIFEST_SCHEMA,
        abi_version: COMPONENT_ABI_VERSION,
        identity: identity.clone(),
        provides: Vec::new(),
        features: Vec::new(),
        default_features: false,
        library: ComponentLibrary {
            file: "libdemo.so".into(),
            sha256: sha(LIBRARY),
            size: LIBRARY.len() as u64,
        },
    };
    let manifest_bytes = manifest.canonical_bytes().unwrap();
    let mut compressed = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut compressed, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        append(&mut builder, "component.json", &manifest_bytes);
        append(&mut builder, "libdemo.so", LIBRARY);
        builder.into_inner().unwrap().finish().unwrap();
    }
    let path = dir.join("demo.tar.gz");
    std::fs::write(&path, &compressed).unwrap();
    serde_json::json!({
        "schema_version": 2,
        "public_keys": {},
        "artifacts": [{
            "identity": identity,
            "provides": [],
            "mode": "download",
            "url": "https://example.invalid/releases/demo.tar.gz?token=1",
            "sha256": sha(&compressed),
            "size": compressed.len(),
            "manifest_sha256": sha(&manifest_bytes),
            "key_id": "",
        }],
    })
    .to_string()
}

struct Fixture {
    lock: String,
    archives: tempfile::TempDir,
    cache: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let archives = tempfile::tempdir().unwrap();
        let lock = archive(archives.path());
        Self {
            lock,
            archives,
            cache: tempfile::tempdir().unwrap(),
        }
    }

    fn host(&self, source: Arc<dyn ArtifactSource>, offline: bool) -> ComponentHost {
        let mut options = HostOptions::new(self.lock.clone(), self.cache.path().to_path_buf());
        options.target = Some(TARGET.into());
        options.allow_unsigned = true;
        options.offline = offline;
        options.artifact_source = Some(source);
        ComponentHost::new(options).unwrap()
    }

    fn dir_host(&self) -> ComponentHost {
        self.host(Arc::new(DirSource::new(self.archives.path())), false)
    }

    fn archive_path(&self) -> std::path::PathBuf {
        self.archives.path().join("demo.tar.gz")
    }
}

#[derive(Debug, Default)]
struct Counting {
    calls: AtomicUsize,
    requests: std::sync::Mutex<Vec<ArtifactRequest>>,
    inner: Option<DirSource>,
}

impl ArtifactSource for Counting {
    fn fetch(&self, request: &ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        match &self.inner {
            Some(inner) => inner.fetch(request),
            None => anyhow::bail!("counting source has no archives"),
        }
    }
}

#[test]
fn a_directory_source_installs_a_component_with_no_network() {
    let f = Fixture::new();
    let host = f.dir_host();
    assert_eq!(host.ensure_frontend(ID, true), Availability::InstalledNow);
    assert_eq!(host.check_cache(ID).unwrap(), CacheCheck::Intact);
    assert_eq!(host.ensure_frontend(ID, true), Availability::InstalledNow, "remembered");
}

/// A source that has no archive for the component, said the typed way a real source says it.
#[derive(Debug)]
struct Missing;

impl ArtifactSource for Missing {
    fn fetch(&self, _request: &ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>> {
        Err(ComponentError::ArtifactNotFound {
            component_id: ID.into(),
            target: TARGET.into(),
        }
        .into())
    }
}

#[test]
fn a_source_with_no_archive_reports_a_download_failure() {
    let f = Fixture::new();
    let host = f.host(Arc::new(Missing), false);
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("a source with no archive must not install");
    };
    assert_eq!(
        unavailable.kind,
        UnavailableKind::DownloadFailed,
        "{}",
        unavailable.detail
    );
}

#[test]
fn a_cached_component_is_present_and_the_source_is_not_called() {
    let f = Fixture::new();
    assert_eq!(f.dir_host().ensure_frontend(ID, true), Availability::InstalledNow);
    let counting = Arc::new(Counting::default());
    let host = f.host(counting.clone(), false);
    assert_eq!(host.ensure_frontend(ID, true), Availability::Present);
    assert_eq!(counting.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn the_request_carries_the_lock_entry() {
    let f = Fixture::new();
    let counting = Arc::new(Counting {
        inner: Some(DirSource::new(f.archives.path())),
        ..Counting::default()
    });
    let host = f.host(counting.clone(), false);
    assert_eq!(host.ensure_frontend(ID, true), Availability::InstalledNow);
    let requests = counting.requests.lock().unwrap();
    let bytes = std::fs::read(f.archive_path()).unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.component, ID);
    assert_eq!(request.version, "1.2.3");
    assert_eq!(request.url, "https://example.invalid/releases/demo.tar.gz?token=1");
    assert_eq!(request.sha256, sha(&bytes));
    assert_eq!(request.size, bytes.len() as u64);
}

#[test]
fn a_tampered_archive_is_rejected_before_installation() {
    let f = Fixture::new();
    let mut bytes = std::fs::read(f.archive_path()).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(f.archive_path(), &bytes).unwrap();
    let host = f.dir_host();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("a tampered archive must not install");
    };
    assert_eq!(
        unavailable.kind,
        UnavailableKind::VerifyFailed,
        "{}",
        unavailable.detail
    );
    assert_eq!(host.check_cache(ID).unwrap(), CacheCheck::NotCached);
}

#[test]
fn a_truncated_or_padded_archive_is_rejected() {
    for edit in [|b: &mut Vec<u8>| b.truncate(b.len() / 2), |b: &mut Vec<u8>| b.push(0)] {
        let f = Fixture::new();
        let mut bytes = std::fs::read(f.archive_path()).unwrap();
        edit(&mut bytes);
        std::fs::write(f.archive_path(), &bytes).unwrap();
        let host = f.dir_host();
        let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
            panic!("a wrong-size archive must not install");
        };
        assert_eq!(
            unavailable.kind,
            UnavailableKind::VerifyFailed,
            "{}",
            unavailable.detail
        );
        assert_eq!(host.check_cache(ID).unwrap(), CacheCheck::NotCached);
    }
}

#[test]
fn a_missing_archive_is_a_download_failure() {
    let f = Fixture::new();
    std::fs::remove_file(f.archive_path()).unwrap();
    let Availability::Unavailable(unavailable) = f.dir_host().ensure_frontend(ID, true) else {
        panic!("a missing archive must not install");
    };
    assert_eq!(unavailable.kind, UnavailableKind::DownloadFailed);
    assert!(
        unavailable.detail.contains("no archive for component"),
        "{}",
        unavailable.detail
    );
}

#[test]
fn the_offline_source_reports_not_installed() {
    let f = Fixture::new();
    let host = f.host(Arc::new(OfflineSource), false);
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("the offline source never installs");
    };
    assert_eq!(unavailable.kind, UnavailableKind::Offline);
}

#[test]
fn offline_and_install_never_do_not_call_the_source() {
    for (offline, allow_install, expected) in [
        (true, true, UnavailableKind::Offline),
        (false, false, UnavailableKind::InstallNever),
    ] {
        let f = Fixture::new();
        let counting = Arc::new(Counting {
            inner: Some(DirSource::new(f.archives.path())),
            ..Counting::default()
        });
        let host = f.host(counting.clone(), offline);
        let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, allow_install) else {
            panic!("must not install");
        };
        assert_eq!(unavailable.kind, expected);
        assert_eq!(counting.calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn a_damaged_cached_copy_is_repaired_from_the_source() {
    let f = Fixture::new();
    let host = f.dir_host();
    assert_eq!(host.ensure_frontend(ID, true), Availability::InstalledNow);
    let library = host.manager().unwrap().cache_path(ID).unwrap().join("libdemo.so");
    std::fs::write(&library, &LIBRARY[..4]).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&library).unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
        .unwrap();
    let repaired = f.dir_host();
    assert_eq!(repaired.ensure_frontend(ID, true), Availability::InstalledNow);
    assert!(repaired.was_repaired(ID));
    assert_eq!(repaired.check_cache(ID).unwrap(), CacheCheck::Intact);
}

#[test]
fn without_a_source_the_download_path_is_unchanged() {
    let f = Fixture::new();
    let mut options = HostOptions::new(f.lock.clone(), f.cache.path().to_path_buf());
    options.target = Some(TARGET.into());
    options.allow_unsigned = true;
    let host = ComponentHost::new(options).unwrap();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("the unreachable URL must fail to download");
    };
    assert_eq!(unavailable.kind, UnavailableKind::DownloadFailed);
}

/// A source cannot install into a cache the host could not open, so a store-only run never asks it
/// for bytes: a component no store holds stays unavailable instead of being fetched.
#[cfg(unix)]
#[test]
fn a_source_is_not_asked_for_bytes_when_the_cache_cannot_be_created() {
    let f = Fixture::new();
    // Under the target directory, so no world-writable parent (such as `/tmp`) is on the store's path.
    let base = tempfile::Builder::new()
        .prefix("source-store-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let store = base.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let blocker = base.path().join("not-a-directory");
    std::fs::write(&blocker, b"").unwrap();
    let counting = Arc::new(Counting {
        inner: Some(DirSource::new(f.archives.path())),
        ..Counting::default()
    });
    let mut options = HostOptions::new(f.lock.clone(), blocker.join("cache")).with_stores([store]);
    options.target = Some(TARGET.into());
    options.allow_unsigned = true;
    options.artifact_source = Some(counting.clone());
    let host = ComponentHost::new(options).unwrap();
    let Availability::Unavailable(unavailable) = host.ensure_frontend(ID, true) else {
        panic!("a source installed into a cache the host could not open");
    };
    assert_eq!(unavailable.kind, UnavailableKind::DownloadFailed);
    assert_eq!(
        counting.calls.load(Ordering::SeqCst),
        0,
        "the source is never asked for bytes without a usable cache"
    );
}
