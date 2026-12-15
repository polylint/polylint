//! Drift test for the compiled component index (`crates/poly-component-index/data/index.json`).
//!
//! The index is regenerated from the registered engines: each engine is described through the
//! same `engine_desc` mapping the component producers use and grouped by component through
//! `PLACEMENT`. The committed file must equal the regeneration.
//! Refresh it with `UPDATE_INDEX=1 cargo test -p poly-core --test component_index`.

#![cfg(feature = "all-engines")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use poly_component_index::{Component, ComponentIndex, ComponentKind};
use poly_core::registered_engines;
use poly_engine_api::desc::engine_desc;

/// Where an engine ships: a downloadable component or the always-compiled core.
enum Placement {
    Component(&'static str),
    Core,
}

use Placement::{Component as In, Core};

/// Engine name to placement (docs/size-baseline.md "Decisions"). An engine missing here fails the
/// test, so a new engine must be placed deliberately.
const PLACEMENT: &[(&str, Placement)] = &[
    ("ruff", In("python")),
    ("python-types", In("python")),
    ("sqruff", In("sql")),
    ("mago", In("php")),
    ("alejandra", In("nix")),
    ("typos", In("typos")),
    ("astgrep", In("astgrep")),
    ("dockerfile", In("misc")),
    ("dotenv", In("misc")),
    ("hcl", In("misc")),
    ("graphql", In("misc")),
    ("ini", In("misc")),
    ("typstyle", In("misc")),
    ("tex-fmt", In("misc")),
    ("stylua", In("lua")),
    ("selene", In("lua")),
    ("uncomment", In("uncomment")),
    ("jsonschema", In("jsonschema")),
    ("harper", In("prose")),
    ("quality", Core),
    ("treesitter", Core),
    ("polyconfig", Core),
    ("gofmt", Core),
    ("rustfmt", Core),
    ("zigfmt", Core),
    ("shfmt", Core),
    ("shellcheck", Core),
    ("google-java-format", Core),
    ("ktfmt", Core),
    ("styler", Core),
    ("swift-format", Core),
    ("dartfmt", Core),
    ("gleamfmt", Core),
];

/// Components whose engines `poly-core` cannot link (their upstream crates are git pins that live in
/// the `components/` workspace), so their index entries are carried over from the committed index.
/// The family crates' own tests (`components/crates/poly-engines-ruby/tests/rubyfmt.rs`,
/// `components/crates/poly-engines-biome/tests/index.rs`,
/// `components/crates/poly-engines-web/tests/component_index.rs`, and
/// `components-pyrefly/crates/poly-engines-pyrefly/tests/index.rs` for the pyrefly workspace and
/// `components-secrets/crates/poly-engines-secrets/tests/index.rs` for the secrets one and
/// `components-tsrs/crates/poly-engines-tsrs/tests/component_index.rs` for the tsrs one and
/// `components-r/crates/poly-engines-r/tests/component_index.rs` for the R one and
/// `components-rbcop/crates/poly-engines-rbcop/tests/component_index.rs` for the rbcop one) check the
/// entries against the real engines.
const EXTERNAL_COMPONENTS: &[&str] = &[
    "biome", "pyrefly", "r", "rbcop", "ruby", "secrets", "tsrs", "web", "sh", "go",
];

/// Components built outside the `components/` workspace: no bundled build can link them.
const DOWNLOAD_ONLY: &[&str] = &["pyrefly", "r", "rbcop", "secrets", "tsrs"];

/// Components in index order: name, kind, opt-in, cargo features.
const COMPONENTS: &[(&str, ComponentKind, bool, &[&str])] = &[
    ("web", ComponentKind::Engines, false, &["engine-web"]),
    ("python", ComponentKind::Engines, false, &["engine-python"]),
    // Opt-in: ty is the default type checker, and `[engines.python-types] backend = "pyrefly"` selects this one.
    ("pyrefly", ComponentKind::Engines, true, &["engine-pyrefly"]),
    // Opt-in and cross-cutting: nothing scans for secrets until `[engines.secrets] enabled = true`.
    ("secrets", ComponentKind::Engines, true, &["engine-secrets"]),
    // Opt-in: `[engines.tsrs] enabled = true` selects this TypeScript type checker.
    ("tsrs", ComponentKind::Engines, true, &["engine-tsrs"]),
    ("sql", ComponentKind::Engines, false, &["engine-sql"]),
    ("php", ComponentKind::Engines, false, &["engine-php"]),
    ("biome", ComponentKind::Engines, false, &["engine-biome"]),
    ("ruby", ComponentKind::Engines, false, &["engine-ruby"]),
    // rbcop lints Ruby in-process; its Prism 1.9 fork cannot link beside rubyfmt's Prism 2.x, so
    // it lives in its own workspace and no bundled build links it.
    ("rbcop", ComponentKind::Engines, false, &["engine-rbcop"]),
    // air formats and jarl lints R; both pin a biome of their own, so no bundled build links them.
    ("r", ComponentKind::Engines, false, &["engine-r"]),
    ("nix", ComponentKind::Engines, false, &["engine-nix"]),
    ("typos", ComponentKind::Engines, true, &["engine-typos"]),
    ("astgrep", ComponentKind::Engines, false, &["engine-astgrep"]),
    ("uncomment", ComponentKind::Engines, true, &["engine-uncomment"]),
    ("jsonschema", ComponentKind::Engines, true, &["engine-jsonschema"]),
    ("prose", ComponentKind::Engines, true, &["engine-prose"]),
    ("lua", ComponentKind::Engines, false, &["engine-lua"]),
    (
        "misc",
        ComponentKind::Engines,
        false,
        &[
            "engine-dockerfile",
            "engine-dotenv",
            "engine-hcl",
            "engine-ini",
            "engine-graphql",
            "engine-typst",
            "engine-latex",
        ],
    ),
    // The `sh` sidecar is a Go executable, so its entry is carried over like the git-pinned
    // families'; `components/sidecars/sh` and `poly-component-host/tests/sidecar.rs` check it against the
    // real executable. `engine-shfmt` is the poly-core feature that keeps the host `shfmt` instead.
    ("sh", ComponentKind::Sidecar, false, &["engine-shfmt"]),
    // The `go` sidecar (gofumpt and goimports grouping) is carried over the same way;
    // `engine-gofmt` keeps the host `gofmt` in a bundled build.
    ("go", ComponentKind::Sidecar, false, &["engine-gofmt"]),
    ("mcp", ComponentKind::Frontend, false, &[]),
];

/// Language aliases usable as presets, mapped to the language ids they cover.
const ALIASES: &[(&str, &[&str])] = &[
    ("js", &["javascript", "jsx"]),
    ("ts", &["typescript", "tsx"]),
    ("json", &["json", "jsonc"]),
    // Presets for the skif project check, which lives in the `web` component and reads these files.
    ("skif", &["javascript", "jsx", "typescript", "tsx", "json"]),
    ("js-deps", &["javascript", "jsx", "typescript", "tsx", "json"]),
    ("css", &["css", "scss", "less"]),
    ("markdown", &["markdown", "mdx"]),
    ("yaml", &["yaml"]),
    ("toml", &["toml"]),
    (
        "html",
        &[
            "html", "vue", "svelte", "astro", "angular", "jinja", "vento", "mustache", "xml",
        ],
    ),
    ("python", &["python"]),
    ("shell", &["shell"]),
    ("go", &["go"]),
    ("php", &["php"]),
    ("sql", &["sql"]),
    ("nix", &["nix"]),
    ("ruby", &["ruby"]),
    ("r", &["r"]),
    ("graphql", &["graphql"]),
    ("dockerfile", &["dockerfile"]),
    ("hcl", &["hcl"]),
    ("dotenv", &["dotenv"]),
    ("typst", &["typst"]),
    ("latex", &["latex"]),
    ("lua", &["lua"]),
];

fn index_path() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../poly-component-index/data/index.json"
    ))
}

fn regenerate(committed: &ComponentIndex) -> ComponentIndex {
    let placement: BTreeMap<&str, &Placement> = PLACEMENT.iter().map(|(name, p)| (*name, p)).collect();
    let mut by_component: BTreeMap<&str, Vec<poly_component_protocol::WireEngineDesc>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for engine in registered_engines() {
        let desc = engine_desc(engine.as_ref());
        seen.insert(desc.name.clone());
        match placement.get(desc.name.as_str()) {
            None => panic!("engine `{}` has no entry in PLACEMENT", desc.name),
            Some(Core) => {}
            Some(In(component)) => {
                let engines = by_component.entry(component).or_default();
                if !engines.contains(&desc) {
                    engines.push(desc);
                }
            }
        }
    }
    let stale: Vec<_> = PLACEMENT
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| !seen.contains(*n))
        .collect();
    assert!(
        stale.is_empty(),
        "PLACEMENT names engines that are not registered: {stale:?}"
    );

    let components: Vec<Component> = COMPONENTS
        .iter()
        .map(|(name, kind, opt_in, features)| {
            let mut engines = by_component.remove(name).unwrap_or_default();
            if EXTERNAL_COMPONENTS.contains(name) {
                engines = committed.component(name).map(|c| c.engines.clone()).unwrap_or_default();
            }
            engines.sort_by(|a, b| (&a.name, &a.languages).cmp(&(&b.name, &b.languages)));
            Component {
                name: (*name).to_owned(),
                kind: *kind,
                opt_in: *opt_in,
                download_only: DOWNLOAD_ONLY.contains(name),
                features: features.iter().map(|f| (*f).to_owned()).collect(),
                engines,
                lock_sha: committed.component(name).and_then(|c| c.lock_sha.clone()),
            }
        })
        .collect();
    assert!(
        by_component.is_empty(),
        "PLACEMENT names unknown components: {:?}",
        by_component.keys()
    );

    let mut presets = BTreeMap::new();
    let all: Vec<String> = components
        .iter()
        .filter(|c| c.kind.hosts_engines() && !c.opt_in)
        .map(|c| c.name.clone())
        .collect();
    presets.insert("all".to_owned(), all);
    for (alias, languages) in ALIASES {
        // Opt-in components stay out of aliases as they do out of `all`: the alias names the default set.
        let serving: Vec<String> = components
            .iter()
            .filter(|c| {
                !c.opt_in
                    && c.engines
                        .iter()
                        .any(|e| e.languages.iter().any(|l| languages.contains(&l.as_str())))
            })
            .map(|c| c.name.clone())
            .collect();
        assert!(!serving.is_empty(), "alias `{alias}` matches no component");
        presets.insert((*alias).to_owned(), serving);
    }
    ComponentIndex {
        schema: 1,
        components,
        presets,
    }
}

fn render(index: &ComponentIndex) -> String {
    let mut text = serde_json::to_string_pretty(index).expect("index serializes");
    text.push('\n');
    text
}

#[test]
fn committed_index_matches_the_registered_engines() {
    let path = index_path();
    let committed_text = std::fs::read_to_string(&path).expect("index.json is committed");
    let committed = ComponentIndex::parse(&committed_text).expect("index.json parses");
    let generated = render(&regenerate(&committed));
    if std::env::var_os("UPDATE_INDEX").is_some() {
        std::fs::write(&path, &generated).expect("write index.json");
        return;
    }
    // Compared as JSON values: `poly fmt` owns the committed file's layout.
    let committed_value: serde_json::Value = serde_json::from_str(&committed_text).expect("committed index is JSON");
    let generated_value: serde_json::Value = serde_json::from_str(&generated).expect("generated index is JSON");
    assert!(
        committed_value == generated_value,
        "component index drifted; regenerate with `UPDATE_INDEX=1 cargo test -p poly-core --test component_index`"
    );
}

#[test]
fn every_engine_component_hosts_engines_and_every_engine_has_one_home() {
    let committed = ComponentIndex::parse(&std::fs::read_to_string(index_path()).expect("index.json is committed"))
        .expect("index.json parses");
    let index = regenerate(&committed);
    for component in &index.components {
        assert_eq!(
            component.kind.hosts_engines(),
            !component.engines.is_empty(),
            "component `{}`",
            component.name
        );
    }
    let mut homes: BTreeMap<&str, &str> = BTreeMap::new();
    for component in &index.components {
        for engine in &component.engines {
            let previous = homes.insert(&engine.name, &component.name);
            assert!(
                previous.is_none_or(|p| p == component.name),
                "engine `{}` is in two components",
                engine.name
            );
        }
    }
}

/// The version a `go.mod` requires for `module`, from a single-line `require` or a `require (` block.
fn go_mod_require<'a>(go_mod: &'a str, module: &str) -> &'a str {
    let mut in_block = false;
    for line in go_mod.lines() {
        let line = line.trim();
        if line == "require (" {
            in_block = true;
            continue;
        }
        if in_block && line == ")" {
            in_block = false;
            continue;
        }
        let candidate = if in_block {
            line
        } else {
            line.strip_prefix("require ").unwrap_or("")
        };
        let mut fields = candidate.split_whitespace();
        if fields.next() == Some(module) {
            return fields
                .next()
                .unwrap_or_else(|| panic!("`{module}` has no version in the go.mod"));
        }
    }
    panic!("`{module}` is not required by the go.mod");
}

/// The `sh` and `go` sidecars are Go executables, so `EXTERNAL_COMPONENTS` carries their index
/// entries over verbatim and no in-process engine checks them. The host compares the description,
/// version included, when it loads a sidecar (`poly-component-host/src/slot.rs`), so a bumped Go
/// module would otherwise advertise the previous version and fail the manifest handshake. Read
/// each `go.mod` instead; this is static and needs no Go toolchain.
#[test]
fn sidecar_versions_match_their_go_mods() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let committed = ComponentIndex::parse(&std::fs::read_to_string(index_path()).expect("index.json is committed"))
        .expect("index.json parses");
    let engine_version = |component: &str, engine: &str| {
        committed
            .component(component)
            .unwrap_or_else(|| panic!("index lists no `{component}` component"))
            .engines
            .iter()
            .find(|candidate| candidate.name == engine)
            .unwrap_or_else(|| panic!("component `{component}` hosts no `{engine}` engine"))
            .version
            .as_str()
    };

    let sh_mod = std::fs::read_to_string(root.join("components/sidecars/sh/go.mod")).expect("read the sh go.mod");
    assert_eq!(
        engine_version("sh", "shfmt"),
        go_mod_require(&sh_mod, "mvdan.cc/sh/v3"),
        "the `sh` sidecar's index version must be the mvdan.cc/sh/v3 version from its go.mod",
    );

    let go_mod = std::fs::read_to_string(root.join("components/sidecars/go/go.mod")).expect("read the go go.mod");
    let expected = format!(
        "gofumpt-{}+x-tools-{}",
        go_mod_require(&go_mod, "mvdan.cc/gofumpt"),
        go_mod_require(&go_mod, "golang.org/x/tools"),
    );
    assert_eq!(
        engine_version("go", "gofmt"),
        expected,
        "the `go` sidecar's index version must be gofumpt-<gofumpt>+x-tools-<x/tools> from its go.mod",
    );
}
