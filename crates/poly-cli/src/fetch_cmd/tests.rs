//! The manifest over a fake component lock and a temporary cache, and over locked catalog tools.

use poly_component_host::{ComponentHost, HostOptions};
use poly_component_index::{Component, ComponentIndex};
use poly_config::ToolsConfig;
use poly_config::tool_lock::{LockedAsset, LockedTool};
use tempfile::TempDir;

use super::plan::{self, Artifact, Document, Kind, Unresolved};
use super::{fetch_tool, outcome};

const TARGET: &str = "test-target";
const OTHER_TARGET: &str = "other-target";
const DEMO_SHA: &str = "abababababababababababababababababababababababababababababababab";
const OTHER_SHA: &str = "2323232323232323232323232323232323232323232323232323232323232323";
const TFLINT_URL: &str = "https://github.com/terraform-linters/tflint/releases/download/v0.1.0/tflint_linux_amd64.zip";
const TFLINT_SHA: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const LINUX_TRIPLE: &str = "x86_64-unknown-linux-gnu";

fn component(name: &str) -> Component {
    Component {
        name: name.into(),
        features: vec![format!("engine-{name}")],
        ..Component::default()
    }
}

fn index() -> ComponentIndex {
    ComponentIndex {
        schema: 1,
        components: vec![component("demo"), component("baked")],
        presets: [("all".to_owned(), vec!["demo".to_owned(), "baked".to_owned()])].into(),
    }
}

fn is_baked(component: &Component) -> bool {
    component.name == "baked"
}

fn lock() -> String {
    let entry = |target: &str, sha: &str, file: &str| {
        format!(
            r#"{{"identity":{{"crate_name":"c","component":"demo","version":"1.0.0","target":"{target}",
                "feature_hash":"{h}","contract_hash":"{h}"}},
              "provides":[],"mode":"download","url":"https://127.0.0.1:9/unreachable/{file}",
              "sha256":"{sha}","size":1,"manifest_sha256":"{h}","key_id":""}}"#,
            h = "11".repeat(32)
        )
    };
    format!(
        r#"{{"schema_version":2,"public_keys":{{}},"artifacts":[{},{}]}}"#,
        entry(TARGET, DEMO_SHA, "demo.tar.gz"),
        entry(OTHER_TARGET, OTHER_SHA, "demo-other.tar.gz")
    )
}

fn host(tmp: &TempDir, target: &str) -> ComponentHost {
    let mut options = HostOptions::new(lock(), tmp.path().join("cache"));
    options.allow_unsigned = true;
    options.offline = true;
    options.target = Some(target.into());
    ComponentHost::new(options).unwrap()
}

fn needed() -> Vec<String> {
    vec!["demo".to_owned(), "baked".to_owned()]
}

fn tools_config() -> ToolsConfig {
    toml::from_str(
        "[tflint]\nenabled = true\ninstall = \"auto\"\n[golangci-lint]\nenabled = true\ninstall = \"auto\"\n",
    )
    .unwrap()
}

fn locked_tflint(version: &str) -> LockedTool {
    LockedTool {
        name: "tflint".into(),
        version: version.into(),
        assets: vec![LockedAsset {
            platform: "linux-x86_64".into(),
            url: TFLINT_URL.into(),
            sha256: TFLINT_SHA.into(),
            member: Some("tflint".into()),
        }],
    }
}

#[test]
fn a_component_is_named_with_its_digest_and_cache_location_and_a_linked_one_is_left_out() {
    let tmp = TempDir::new().unwrap();
    let host = host(&tmp, TARGET);
    let (artifacts, unresolved) = plan::components(&index(), &needed(), &is_baked, Ok(&host), TARGET);
    assert!(unresolved.is_empty(), "{unresolved:?}");
    assert_eq!(
        artifacts.len(),
        1,
        "the linked component needs no download: {artifacts:?}"
    );
    let demo = &artifacts[0];
    assert_eq!(
        (
            demo.kind,
            demo.name.as_str(),
            demo.version.as_str(),
            demo.platform.as_str()
        ),
        (Kind::Component, "demo", "1.0.0", TARGET)
    );
    assert_eq!(demo.sha256, DEMO_SHA);
    assert_eq!(demo.url, "https://127.0.0.1:9/unreachable/demo.tar.gz");
    let cache = tmp.path().canonicalize().unwrap().join("cache");
    assert!(demo.dest.starts_with(&cache.display().to_string()), "{}", demo.dest);
    assert!(demo.dest.contains(DEMO_SHA), "{}", demo.dest);
}

#[test]
fn another_target_names_that_targets_artifact() {
    let tmp = TempDir::new().unwrap();
    let host = host(&tmp, OTHER_TARGET);
    let (artifacts, _) = plan::components(&index(), &needed(), &is_baked, Ok(&host), OTHER_TARGET);
    assert_eq!(artifacts[0].sha256, OTHER_SHA);
    assert_eq!(artifacts[0].platform, OTHER_TARGET);
}

#[test]
fn a_component_without_a_host_is_unresolved_with_the_reason() {
    let (artifacts, unresolved) = plan::components(&index(), &needed(), &is_baked, Err("no lock"), "");
    assert!(artifacts.is_empty());
    assert_eq!(
        unresolved,
        vec![Unresolved {
            kind: Kind::Component,
            name: "demo".into(),
            reason: "no lock".into()
        }]
    );
}

#[test]
fn a_component_the_lock_does_not_publish_for_the_platform_is_unresolved() {
    let tmp = TempDir::new().unwrap();
    let host = host(&tmp, TARGET);
    let mut index = index();
    index.components.push(component("extra"));
    let needed = vec!["extra".to_owned()];
    let (artifacts, unresolved) = plan::components(&index, &needed, &is_baked, Ok(&host), TARGET);
    assert!(artifacts.is_empty());
    assert_eq!(unresolved.len(), 1);
    assert!(unresolved[0].reason.contains("publishes no `extra`"), "{unresolved:?}");
}

#[test]
fn an_unknown_platform_fails_and_lists_the_targets_the_lock_has() {
    assert!(plan::require_target(&lock(), TARGET).is_ok());
    let error = plan::require_target(&lock(), "riscv-nowhere").unwrap_err().to_string();
    assert!(error.contains("`riscv-nowhere`"), "{error}");
    assert!(error.contains("other-target, test-target"), "{error}");
}

#[test]
fn a_lock_with_no_artifacts_covers_no_target() {
    let error = plan::require_target(r#"{"schema_version":2,"public_keys":{},"artifacts":[]}"#, TARGET)
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("it covers: none"), "{error}");
}

#[test]
fn a_locked_tool_is_named_with_its_digest_and_an_unlocked_one_is_unresolved() {
    let (tools, unresolved) = plan::tools(&tools_config(), &[locked_tflint("0.1.0")], Some(LINUX_TRIPLE));
    assert_eq!(tools.len(), 1, "{tools:?}");
    let artifact = Artifact::from(&tools[0]);
    assert_eq!(
        (artifact.kind, artifact.name.as_str(), artifact.version.as_str()),
        (Kind::Tool, "tflint", "0.1.0")
    );
    assert_eq!(
        (artifact.sha256.as_str(), artifact.url.as_str()),
        (TFLINT_SHA, TFLINT_URL)
    );
    assert_eq!(artifact.platform, "linux-x86_64");
    assert!(
        std::path::Path::new(&artifact.dest).ends_with("tools/tflint/0.1.0/tflint"),
        "{}",
        artifact.dest
    );
    assert_eq!(
        unresolved,
        vec![Unresolved {
            kind: Kind::Tool,
            name: "golangci-lint".into(),
            reason: "not locked; run `poly lock`".into()
        }]
    );
}

#[test]
fn a_tool_locked_at_another_version_than_the_config_asks_is_unresolved() {
    let config: ToolsConfig =
        toml::from_str("[tflint]\nenabled = true\ninstall = \"auto\"\nversion = \"0.2.0\"\n").unwrap();
    let (tools, unresolved) = plan::tools(&config, &[locked_tflint("0.1.0")], Some(LINUX_TRIPLE));
    assert!(tools.is_empty());
    assert!(unresolved[0].reason.contains("poly.lock pins 0.1.0"), "{unresolved:?}");
}

#[test]
fn a_tool_with_no_asset_for_the_platform_is_unresolved() {
    let (tools, unresolved) = plan::tools(&tools_config(), &[locked_tflint("0.1.0")], Some("aarch64-apple-darwin"));
    assert!(tools.is_empty());
    assert!(
        unresolved
            .iter()
            .any(|entry| entry.name == "tflint" && entry.reason.contains("darwin-aarch64")),
        "{unresolved:?}"
    );
}

#[test]
fn a_locked_url_off_the_catalogs_origin_is_unresolved_not_planned() {
    let mut locked = locked_tflint("0.1.0");
    locked.assets[0].url = "https://attacker.example/tflint.zip".into();
    let (tools, unresolved) = plan::tools(&tools_config(), &[locked], Some(LINUX_TRIPLE));
    assert!(tools.is_empty());
    assert!(
        unresolved
            .iter()
            .any(|entry| entry.name == "tflint" && entry.reason.contains("refusing")),
        "{unresolved:?}"
    );
}

#[test]
fn offline_a_missing_tool_fails_naming_it_and_where_it_would_land() {
    let (tools, _) = plan::tools(&tools_config(), &[locked_tflint("0.1.0")], Some(LINUX_TRIPLE));
    let result = fetch_tool(&tools[0], true);
    assert_eq!((result.action, result.name.as_str()), ("failed", "tflint"));
    let expected = std::path::Path::new("tools")
        .join("tflint")
        .join("0.1.0")
        .join("tflint");
    assert!(result.detail.unwrap().contains(&expected.display().to_string()));
}

#[test]
fn the_document_is_sorted_versioned_and_omits_results_for_a_plan() {
    let tmp = TempDir::new().unwrap();
    let host = host(&tmp, TARGET);
    let (mut artifacts, unresolved) = plan::components(&index(), &needed(), &is_baked, Ok(&host), TARGET);
    let (tools, unlocked) = plan::tools(&tools_config(), &[locked_tflint("0.1.0")], Some(LINUX_TRIPLE));
    artifacts.extend(tools.iter().map(Artifact::from));
    let document = Document::new(artifacts, [unresolved, unlocked].concat());
    let json: serde_json::Value = serde_json::to_value(&document).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["artifacts"][0]["kind"], "component");
    assert_eq!(json["artifacts"][1]["kind"], "tool");
    assert_eq!(json["unresolved"][0]["name"], "golangci-lint");
    assert!(json.get("results").is_none(), "{json}");
    assert!(document.ok());
}

#[test]
fn a_failed_result_makes_the_document_not_ok() {
    let mut document = Document::new(Vec::new(), Vec::new());
    document.results.push(outcome(Kind::Tool, "tflint", "installed", None));
    assert!(document.ok());
    document
        .results
        .push(outcome(Kind::Tool, "golangci-lint", "failed", Some("offline".into())));
    assert!(!document.ok());
}
