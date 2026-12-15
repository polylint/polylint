//! Committed component index entry for `rbcop` equals what this crate's engine describes.

use poly_component_index::ComponentIndex;
use poly_engine_api::desc::engine_desc;
use poly_engine_api::language::Language;
use poly_engines_rbcop::engines_for;

#[test]
fn the_committed_index_describes_the_rbcop_component() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates/poly-component-index/data/index.json");
    let text = std::fs::read_to_string(&path).expect("index.json is committed");
    let mut index = ComponentIndex::parse(&text).expect("index.json parses");
    let described: Vec<_> = engines_for(&Language::Ruby)
        .iter()
        .map(|engine| engine_desc(engine.as_ref()))
        .collect();
    if std::env::var_os("UPDATE_INDEX").is_some() {
        index
            .components
            .iter_mut()
            .find(|c| c.name == "rbcop")
            .expect("the index declares the rbcop component; run the poly-core index test with UPDATE_INDEX=1 first")
            .engines = described;
        let mut rendered = serde_json::to_string_pretty(&index).expect("index serializes");
        rendered.push('\n');
        std::fs::write(&path, rendered).expect("write index.json");
        return;
    }
    let component = index
        .component("rbcop")
        .expect("the index declares the rbcop component");
    assert!(!component.opt_in, "Ruby is linted by default");
    assert!(component.download_only, "no bundled build links rbcop beside rubyfmt");
    assert_eq!(component.engines, described);
}
