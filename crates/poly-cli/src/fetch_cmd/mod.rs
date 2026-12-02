//! `poly fetch` — name, and optionally download, every artifact a run would otherwise fetch lazily.
//!
//! Version 1 covers the downloadable engine components the given paths need (resolved as
//! `poly components status` resolves them) and the catalog tools `poly.lock` pins. `--plan` prints
//! the manifest and never touches the network; without it the missing artifacts are downloaded and
//! verified into the normal caches, and under `--offline` the command only checks them, exiting 2
//! when one is missing. Tools the lock does not pin are listed as unresolved: `poly lock` stays the
//! one place tool resolution happens.

mod plan;
mod render;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use poly_component_host::{Availability, ComponentHost};
use poly_core::components::{host_options, needed_component_names};
use poly_core::engines::catalog_tool::ToolArtifact;

use crate::OutputFormat;
use plan::{Artifact, Document, Kind, Outcome};

/// `poly fetch` arguments.
#[derive(Args)]
pub struct FetchArgs {
    /// Print what would be fetched and fetch nothing. Never reaches the network.
    #[arg(long)]
    plan: bool,

    /// The target triple to fetch for (default: this host). Fails when the component lock has no
    /// entry for it, and lists the targets it does have.
    #[arg(long, value_name = "TRIPLE")]
    platform: Option<String>,

    /// Output format.
    #[arg(long, value_enum, default_value_t = OutputFormat::Pretty)]
    format: OutputFormat,

    /// Files or directories to inspect (default: the current directory).
    paths: Vec<PathBuf>,
}

/// Run `poly fetch`, mapping any error to exit code 2.
pub fn run_fetch(args: FetchArgs) -> ExitCode {
    match run(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("poly fetch: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// The host over the embedded component lock for `platform`, or why there is none (a build with no
/// lock has none). An explicit platform the lock does not cover is an error, not a missing host.
fn open_host(platform: Option<&str>, offline: bool) -> anyhow::Result<Result<(ComponentHost, String), String>> {
    let mut options = match host_options() {
        Ok(options) => options,
        Err(error) => return Ok(Err(format!("{error:#}"))),
    };
    if let Some(platform) = platform {
        plan::require_target(&options.lock_json, platform)?;
        options.target = Some(platform.to_owned());
    }
    options.offline = offline;
    options.gate_loads = true;
    let target = options
        .target
        .clone()
        .or_else(|| alef_component_runtime::target::host_target().map(str::to_owned));
    Ok(match ComponentHost::new(options) {
        Ok(host) => target
            .ok_or_else(|| "no components are published for this platform".to_owned())
            .map(|target| (host, target)),
        Err(error) => Err(format!("{error:#}")),
    })
}

fn run(args: FetchArgs) -> anyhow::Result<ExitCode> {
    let offline = crate::offline();
    let repo_root = crate::config_sources::repo_root()?;
    // Planning must not touch the network: a remote `extends` base that is not cached fails with
    // the existing "run `poly lock`" guidance instead of being fetched.
    let resolver = if args.plan {
        crate::config_sources::RemoteExtendsResolver::cache_only(&repo_root)
    } else {
        crate::config_sources::resolver()?
    };
    let loaded = crate::components_cmd::load_config(None, &resolver)?;
    let tool_config = loaded.tools.clone();
    let config: poly_core::Config = loaded.into();
    let paths = if args.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        args.paths
    };
    let index = poly_component_index::index();
    let needed = needed_component_names(index, &paths, &config, &resolver)?;
    let locked = poly_config::tool_lock::read_from_repo(&repo_root)?;

    let host = open_host(args.platform.as_deref(), offline || args.plan)?;
    let host_ref = host.as_ref().map(|(host, target)| (host, target.as_str()));
    let (mut artifacts, mut unresolved) = match &host_ref {
        Ok((host, target)) => plan::components(index, &needed, &crate::components_cmd::is_linked, Ok(host), target),
        Err(reason) => plan::components(index, &needed, &crate::components_cmd::is_linked, Err(reason), ""),
    };
    let (tools, unlocked) = plan::tools(&tool_config, &locked, args.platform.as_deref());
    artifacts.extend(tools.iter().map(Artifact::from));
    unresolved.extend(unlocked);

    let mut document = Document::new(artifacts, unresolved);
    if !args.plan {
        document.results = fetch(&document, host_ref.ok().map(|(host, _)| host), &tools, offline);
    }
    render::emit(args.format, &document)?;
    // A fetch that leaves a needed component unplanned did not do what it was asked, even when
    // every artifact it did name succeeded. Unresolved tools stay a plan note, as documented.
    let missing_component = !args.plan && document.unresolved.iter().any(|entry| entry.kind == Kind::Component);
    Ok(if document.ok() && !missing_component {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

/// Bring every artifact of `document` into its cache. Offline, only check that it is there.
fn fetch(document: &Document, host: Option<&ComponentHost>, tools: &[ToolArtifact], offline: bool) -> Vec<Outcome> {
    document
        .artifacts
        .iter()
        .map(|artifact| match artifact.kind {
            Kind::Component => fetch_component(host, &artifact.name),
            Kind::Tool => tools.iter().find(|tool| tool.name == artifact.name).map_or_else(
                || outcome(Kind::Tool, &artifact.name, "failed", Some("not planned".into())),
                |tool| fetch_tool(tool, offline),
            ),
        })
        .collect()
}

fn outcome(kind: Kind, name: &str, action: &'static str, detail: Option<String>) -> Outcome {
    Outcome {
        kind,
        name: name.to_owned(),
        action,
        detail,
    }
}

fn fetch_component(host: Option<&ComponentHost>, name: &str) -> Outcome {
    let Some(host) = host else {
        return outcome(Kind::Component, name, "failed", Some("no component host".into()));
    };
    match host.ensure(name, true) {
        Availability::Present => outcome(Kind::Component, name, "present", None),
        Availability::InstalledNow if host.was_repaired(name) => outcome(
            Kind::Component,
            name,
            "repaired",
            Some("the cached copy failed verification and was downloaded again".into()),
        ),
        Availability::InstalledNow => outcome(Kind::Component, name, "installed", None),
        Availability::Unavailable(unavailable) => {
            outcome(Kind::Component, name, "failed", Some(unavailable.reason(name)))
        }
    }
}

fn fetch_tool(tool: &ToolArtifact, offline: bool) -> Outcome {
    if tool.is_installed() {
        return outcome(Kind::Tool, &tool.name, "present", None);
    }
    if offline {
        return outcome(
            Kind::Tool,
            &tool.name,
            "failed",
            Some(format!(
                "not in the tool cache and the run is offline ({})",
                tool.dest.display()
            )),
        );
    }
    match tool.install() {
        Ok(()) => outcome(Kind::Tool, &tool.name, "installed", None),
        Err(error) => outcome(Kind::Tool, &tool.name, "failed", Some(format!("{error:#}"))),
    }
}
