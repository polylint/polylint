//! The manifest `poly fetch` prints and acts on: what must be present for a repository on a
//! platform, with the digest that verifies each artifact, and what could not be resolved.

use alef_component_runtime::ComponentLock;
use poly_component_host::ComponentHost;
use poly_component_index::ComponentIndex;
use poly_config::ToolsConfig;
use poly_config::tool_lock::LockedTool;
use poly_core::engines::catalog_tool::{ToolArtifact, lock_satisfies, lockable_tools, plan_locked_tool};
use serde::Serialize;

/// Version of the `--format json|toon` document.
pub const SCHEMA_VERSION: u32 = 1;

/// What an artifact is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A downloadable engine component.
    Component,
    /// A catalog tool pinned in `poly.lock`.
    Tool,
}

/// One file to fetch, with the digest that verifies it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Artifact {
    /// What it is.
    pub kind: Kind,
    /// Component or tool name.
    pub name: String,
    /// Locked version.
    pub version: String,
    /// The target triple of a component, or the catalog platform key of a tool.
    pub platform: String,
    /// Download URL, as `poly.lock` or the component lock records it.
    pub url: String,
    /// Lower-case hex SHA-256 of the download.
    pub sha256: String,
    /// Where the artifact lands in poly's cache.
    pub dest: String,
}

/// Something the run needs that the plan cannot name a download for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unresolved {
    /// What it is.
    pub kind: Kind,
    /// Component or tool name.
    pub name: String,
    /// Why there is no download to name.
    pub reason: String,
}

/// What happened to one artifact when fetching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// What it is.
    pub kind: Kind,
    /// Component or tool name.
    pub name: String,
    /// `present`, `installed`, `repaired` or `failed`.
    pub action: &'static str,
    /// The reason, for a failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The document `poly fetch` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Document {
    /// Document version.
    pub schema_version: u32,
    /// Everything to fetch.
    pub artifacts: Vec<Artifact>,
    /// What cannot be planned.
    pub unresolved: Vec<Unresolved>,
    /// What fetching did to each artifact (absent under `--plan`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<Outcome>,
}

impl Document {
    /// The plan: artifacts and unresolved entries, in kind then name order.
    pub fn new(mut artifacts: Vec<Artifact>, mut unresolved: Vec<Unresolved>) -> Self {
        artifacts.sort_by(|a, b| (a.kind as u8, &a.name).cmp(&(b.kind as u8, &b.name)));
        unresolved.sort_by(|a, b| (a.kind as u8, &a.name).cmp(&(b.kind as u8, &b.name)));
        Self {
            schema_version: SCHEMA_VERSION,
            artifacts,
            unresolved,
            results: Vec::new(),
        }
    }

    /// Whether no artifact failed.
    pub fn ok(&self) -> bool {
        self.results.iter().all(|outcome| outcome.action != "failed")
    }
}

/// The targets `lock_json` has artifacts for, sorted.
///
/// # Errors
///
/// When the lock is not valid.
pub fn lock_targets(lock_json: &str) -> anyhow::Result<Vec<String>> {
    let lock: ComponentLock = serde_json::from_str(lock_json)?;
    let mut targets: Vec<String> = lock.artifacts.into_iter().map(|entry| entry.identity.target).collect();
    targets.sort();
    targets.dedup();
    Ok(targets)
}

/// Fail unless the component lock has an entry for `platform`, naming the targets it does have.
///
/// # Errors
///
/// When the lock is not valid or has no entry for `platform`.
pub fn require_target(lock_json: &str, platform: &str) -> anyhow::Result<()> {
    let targets =
        lock_targets(lock_json).map_err(|error| anyhow::anyhow!("the component lock is not valid: {error}"))?;
    if targets.iter().any(|target| target == platform) {
        return Ok(());
    }
    let have = if targets.is_empty() {
        "none".to_owned()
    } else {
        targets.join(", ")
    };
    anyhow::bail!("the component lock has no entry for `{platform}`; it covers: {have}")
}

/// The components `needed` names that this build downloads, over the host opened for the target
/// platform. A linked component needs no download and is left out; with no host every needed
/// component is unresolved with the reason there is none.
pub fn components(
    index: &ComponentIndex,
    needed: &[String],
    linked: &dyn Fn(&poly_component_index::Component) -> bool,
    host: Result<&ComponentHost, &str>,
    platform: &str,
) -> (Vec<Artifact>, Vec<Unresolved>) {
    let mut artifacts = Vec::new();
    let mut unresolved = Vec::new();
    for component in index
        .components
        .iter()
        .filter(|c| needed.contains(&c.name) && !linked(c))
    {
        let name = &component.name;
        let planned = host
            .map_err(str::to_owned)
            .and_then(|host| component_artifact(host, name, platform));
        match planned {
            Ok(artifact) => artifacts.push(artifact),
            Err(reason) => unresolved.push(Unresolved {
                kind: Kind::Component,
                name: name.clone(),
                reason,
            }),
        }
    }
    (artifacts, unresolved)
}

fn component_artifact(host: &ComponentHost, name: &str, platform: &str) -> Result<Artifact, String> {
    let manager = host
        .manager()
        .map_err(|error| format!("the component cache is unavailable: {error:#}"))?;
    let entry = manager
        .lock_entry(name)
        .map_err(|_| format!("the component lock publishes no `{name}` for {platform}"))?;
    let dest = manager
        .cache_path(name)
        .map_err(|error| format!("cannot place `{name}` in the component cache: {error}"))?;
    Ok(Artifact {
        kind: Kind::Component,
        name: name.to_owned(),
        version: entry.identity.version.clone(),
        platform: entry.identity.target.clone(),
        url: entry.url.clone(),
        sha256: entry.sha256.clone(),
        dest: dest.display().to_string(),
    })
}

/// The tools the config makes `poly lock` pin, planned from `locked` for `triple` (the host when
/// `None`). A tool the lock does not pin, or pins at a version the config does not ask for, is
/// unresolved: `poly lock` is the one place resolution happens.
pub fn tools(tools: &ToolsConfig, locked: &[LockedTool], triple: Option<&str>) -> (Vec<ToolArtifact>, Vec<Unresolved>) {
    let mut artifacts = Vec::new();
    let mut unresolved = Vec::new();
    for name in lockable_tools(tools) {
        let planned = match (tools.get(&name), locked.iter().find(|entry| entry.name == name)) {
            (Some(config), Some(entry)) if lock_satisfies(config, entry) => plan_locked_tool(entry, triple),
            (_, Some(entry)) => Err(format!(
                "not locked at the requested version (poly.lock pins {}); run `poly lock`",
                entry.version
            )),
            (_, None) => Err("not locked; run `poly lock`".to_owned()),
        };
        match planned {
            Ok(artifact) => artifacts.push(artifact),
            Err(reason) => unresolved.push(Unresolved {
                kind: Kind::Tool,
                name,
                reason,
            }),
        }
    }
    (artifacts, unresolved)
}

impl From<&ToolArtifact> for Artifact {
    fn from(artifact: &ToolArtifact) -> Self {
        Self {
            kind: Kind::Tool,
            name: artifact.name.clone(),
            version: artifact.version.clone(),
            platform: artifact.platform.clone(),
            url: artifact.url.clone(),
            sha256: artifact.sha256.clone(),
            dest: artifact.dest.display().to_string(),
        }
    }
}
