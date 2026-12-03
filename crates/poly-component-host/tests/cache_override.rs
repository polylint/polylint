//! A cache root named by `POLY_COMPONENT_CACHE` runs without the verified stamp, so a library found
//! intact is hashed once per process. The variable is process-global, so this binary holds the one
//! test that sets it.
#![cfg(unix)]

mod archive;

use archive::{ID, host, lock_for, seed, tamper};
use poly_component_host::{Availability, CacheCheck};

#[test]
fn an_overridden_cache_root_hashes_a_library_once_per_process() {
    let base = tempfile::Builder::new()
        .prefix("override-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let lock = lock_for(base.path());
    let cache = base.path().join("cache");
    seed(&lock, &cache);
    // SAFETY: this is the only test in the binary, so no other thread reads the environment.
    #[allow(
        unsafe_code,
        reason = "`set_var` is unsafe, and the single-test binary makes it sound"
    )]
    unsafe {
        std::env::set_var("POLY_COMPONENT_CACHE", &cache);
    }

    let first = host(&lock, &base.path().join("unused"), true, &[]).unwrap();
    assert_eq!(first.ensure_frontend(ID, false), Availability::Present);
    tamper(&lock, &cache);
    assert_eq!(
        first.check_cache(ID).unwrap(),
        CacheCheck::Intact,
        "hashed once, not again"
    );
    assert_eq!(first.check_cache(ID).unwrap(), CacheCheck::Intact);

    let second = host(&lock, &base.path().join("unused"), true, &[]).unwrap();
    assert!(matches!(second.check_cache(ID).unwrap(), CacheCheck::Corrupt(_)));
}
