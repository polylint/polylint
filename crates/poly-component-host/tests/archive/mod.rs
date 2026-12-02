//! A real, unsigned component archive on disk and the lock that names it, for tests that
//! install into a cache root and then serve from it.

#![allow(dead_code, reason = "each test binary uses a different part")]

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use alef_component_runtime::{
    COMPONENT_ABI_VERSION, COMPONENT_MANIFEST_SCHEMA, ComponentIdentity, ComponentLibrary, ComponentManifest,
};
use poly_component_host::{Availability, ComponentHost, HostOptions};
use sha2::{Digest, Sha256};

pub const TARGET: &str = "test-target";
pub const ID: &str = "demo-component";
pub const LIBRARY: &[u8] = b"native library bytes";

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

/// Write the archive into `dir` and return the lock that names it by `file://` URL.
pub fn lock_for(dir: &Path) -> String {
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
            "url": format!("file://{}", path.display()),
            "sha256": sha(&compressed),
            "size": compressed.len(),
            "manifest_sha256": sha(&manifest_bytes),
            "key_id": "",
        }],
    })
    .to_string()
}

/// A host over `lock` with `cache` as its writable root.
pub fn host(lock: &str, cache: &Path, offline: bool, stores: &[PathBuf]) -> anyhow::Result<ComponentHost> {
    let mut options = HostOptions::new(lock, cache).with_stores(stores.iter().cloned());
    options.target = Some(TARGET.into());
    options.offline = offline;
    ComponentHost::new(options)
}

/// Install the component into `cache` (online, from the `file://` archive).
pub fn seed(lock: &str, cache: &Path) {
    let installed = host(lock, cache, false, &[]).unwrap().ensure_frontend(ID, true);
    assert_eq!(installed, Availability::InstalledNow);
}

/// Flip a library byte in the installed object under `cache`, moving the mtime on.
pub fn tamper(lock: &str, cache: &Path) {
    let object = host(lock, cache, true, &[]).unwrap().object_path(ID).unwrap();
    let library = object.join("libdemo.so");
    let mut bytes = std::fs::read(&library).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&library, bytes).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&library).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(30)).unwrap();
}
