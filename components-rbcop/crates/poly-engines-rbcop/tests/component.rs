//! The real `rbcop` component, built by alef from this workspace and loaded from a `file://` dev
//! lock, against the same engine linked in-process.

use std::path::PathBuf;
use std::sync::Arc;

use poly_component_host::{ComponentHost, HostOptions, SlotStatus};
use poly_component_protocol::{PolyComponent, decode_describe};
use poly_engine_api::config::{EngineConfig, GlobalDefaults};
use poly_engine_api::engine::{Engine, SourceFile};
use poly_engine_api::language::Language;
use poly_engines_rbcop::{RbcopComponent, RbcopEngine};

const DEV_LOCK_ENV: &str = "POLY_COMPONENT_DEV_LOCK";

#[test]
fn the_rbcop_component_lints_like_the_in_process_engine() {
    let Some(lock) = std::env::var(DEV_LOCK_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        eprintln!("skipped: {DEV_LOCK_ENV} is not set; run `mise run components:dev rbcop` first");
        return;
    };
    let lock = std::fs::read_to_string(&lock).unwrap_or_else(|e| panic!("reading {lock}: {e}"));
    let cache = tempfile::tempdir().unwrap();
    let host = ComponentHost::new(HostOptions::new(lock, cache.path())).expect("host over the dev lock");

    let describe = decode_describe(&RbcopComponent::default().describe().unwrap()).expect("describe decodes");
    let wire = describe.engines.first().expect("rbcop engine").clone();
    assert_eq!(wire.name, "rbcop");
    let engine = host
        .engine("rbcop", &wire, Some(describe))
        .expect("engine proxy over the component");
    assert_eq!(engine.slot().status(), SlotStatus::Unloaded);
    let cfg = EngineConfig {
        globals: GlobalDefaults::default(),
        indent_width: 2,
        options: toml::Table::new(),
    };
    let src = SourceFile {
        path: PathBuf::from("test.rb"),
        language: Language::Ruby,
        content: Arc::from("x = [1,2]\n"),
    };
    let expected = RbcopEngine.lint(&src, &cfg).expect("in-process lint");
    let actual = engine.lint(&src, &cfg).expect("component lint");
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    assert_eq!(engine.slot().status(), SlotStatus::Ready);
}
