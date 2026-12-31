//! A component download over HTTPS trusts the CAs the machine trusts.
//!
//! The platform verifier reads `SSL_CERT_FILE` only on Linux and the BSDs; on macOS and Windows a
//! private CA can be added only to the system store, which a test must not touch.
#![cfg(all(unix, not(target_vendor = "apple")))]
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(unsafe_code, reason = "setting an environment variable is unsafe")]

mod archive;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use poly_component_host::{Availability, ComponentHost, HostOptions};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

/// Serialises tests in this binary: each one rewrites process-wide env vars.
static ENV_GUARD: Mutex<()> = Mutex::new(());

const PROXY_ENVS: [&str; 6] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

fn new_ca() -> CertifiedIssuer<'static, KeyPair> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

/// Serve `body` to every request on localhost with a leaf certificate signed by `ca`.
fn serve(ca: &CertifiedIssuer<'static, KeyPair>, body: Vec<u8>) -> String {
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .signed_by(&key, ca)
        .unwrap();
    #[expect(deprecated, reason = "ring is enough for a test server")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut connection = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut stream = rustls::Stream::new(&mut connection, &mut socket);
            // A client that rejects the certificate aborts the handshake; wait for the next one.
            if stream.read(&mut [0; 4096]).is_ok() {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        }
    });
    format!("https://localhost:{port}/demo.tar.gz")
}

/// Download the demo component from a server signed by `server_ca`, with `trusted_ca` in
/// `SSL_CERT_FILE`.
fn install(
    server_ca: &CertifiedIssuer<'static, KeyPair>,
    trusted_ca: &CertifiedIssuer<'static, KeyPair>,
) -> Availability {
    let _guard = ENV_GUARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let mut lock: serde_json::Value = serde_json::from_str(&archive::lock_for(dir.path())).unwrap();
    let body = std::fs::read(dir.path().join("demo.tar.gz")).unwrap();
    lock["artifacts"][0]["url"] = serve(server_ca, body).into();
    let ca_file = dir.path().join("ca.pem");
    std::fs::write(&ca_file, trusted_ca.pem()).unwrap();
    // SAFETY: every test in this binary holds ENV_GUARD while it reads or writes the environment.
    unsafe {
        for name in PROXY_ENVS {
            std::env::remove_var(name);
        }
        std::env::remove_var("SSL_CERT_DIR");
        std::env::set_var("SSL_CERT_FILE", &ca_file);
    }

    let mut options = HostOptions::new(lock.to_string(), dir.path().join("cache"));
    options.target = Some(archive::TARGET.into());
    options.allow_unsigned = true;
    ComponentHost::new(options).unwrap().ensure_frontend(archive::ID, true)
}

#[test]
fn should_install_from_a_server_whose_ca_the_machine_trusts() {
    let ca = new_ca();

    assert_eq!(install(&ca, &ca), Availability::InstalledNow);
}

#[test]
fn should_refuse_a_server_whose_ca_the_machine_does_not_trust() {
    let outcome = install(&new_ca(), &new_ca());

    let Availability::Unavailable(unavailable) = outcome else {
        panic!("an unknown issuer must be refused, got {outcome:?}");
    };
    let reason = format!("{unavailable:?}");
    assert!(reason.contains("invalid peer certificate"), "{reason}");
}
