//! One request to the component that hosts a given engine, outside a lint or format run.
//!
//! `poly rules` and the MCP `rules` tool need the ast-grep rule inventory, which only the
//! `astgrep` component holds in a core build. This is the one entry point that makes such a
//! component usable on demand, with the same install policy a run applies, and calls it.

use anyhow::Context;
use poly_component_host::{Availability, ComponentHost};
use poly_component_index::ComponentIndex;
use poly_component_protocol::{Payload, Request, WireProjectInputs};
use poly_config::network;
use poly_config::v2::ComponentInstallPolicy;

use super::preplan::{expected_describe, lock_text};
use super::seam::ComponentServices;
use super::select::{default_cache_root, options_for};
use crate::config::Config;

/// Send `request` to the component hosting `engine` and return its payload.
///
/// The component is installed first when it is not cached, unless the process is offline
/// (`--offline`, `POLY_OFFLINE`) or `[components] install = "never"`. There is no skip policy
/// here: the caller asked for this component's answer, so an unavailable component is an error
/// whatever `on_missing` says. `services` replaces the compiled-in index and the host built from
/// the embedded lock, as a run's context does.
///
/// # Errors
///
/// When no component hosts `engine`, `[components] disable` names it, it cannot be made
/// available, or the call fails.
pub fn call_engine_component(
    services: Option<&ComponentServices>,
    config: &Config,
    engine: &str,
    request: &Request,
) -> anyhow::Result<Payload> {
    call_engine_component_with_body(services, config, engine, request, &[])
}

/// [`call_engine_component`] for a request whose file slices point into `body` (`Request::Adr`).
///
/// # Errors
///
/// As [`call_engine_component`].
pub fn call_engine_component_with_body(
    services: Option<&ComponentServices>,
    config: &Config,
    engine: &str,
    request: &Request,
    body: &[u8],
) -> anyhow::Result<Payload> {
    let index: &ComponentIndex = match services.and_then(ComponentServices::index) {
        Some(index) => index,
        None => poly_component_index::index(),
    };
    let component = index
        .component_for_engine(engine)
        .with_context(|| format!("no engine component hosts `{engine}`"))?;
    let name = component.name.as_str();
    let disabled = config
        .components
        .disable
        .iter()
        .filter_map(|entry| index.expand_preset(entry))
        .flatten()
        .any(|disabled| disabled.name == component.name);
    anyhow::ensure!(
        !disabled,
        "the `{name}` component is disabled by `[components] disable`"
    );

    let host = match services.and_then(ComponentServices::host) {
        Some(host) => std::sync::Arc::clone(host),
        None => {
            let lock_file = services.and_then(ComponentServices::lock_file);
            let lock = lock_text(lock_file).with_context(|| match lock_file {
                Some(_) => format!("the supplied component lock cannot be used, so `{name}` cannot be fetched"),
                None => format!("this build embeds no component lock, so `{name}` cannot be fetched"),
            })?;
            let mut options = options_for(lock);
            options.offline = network::offline();
            options.cache_root = default_cache_root();
            std::sync::Arc::new(ComponentHost::new(options)?)
        }
    };
    let allow_install = config.components.install == ComponentInstallPolicy::Auto;
    match host.ensure(name, allow_install) {
        Availability::Present => {}
        Availability::InstalledNow => tracing::info!(component = name, "installed component"),
        Availability::Unavailable(unavailable) => anyhow::bail!("{}", unavailable.reason(name)),
    }
    let slot = host.slot(name, Some(expected_describe(component)))?;
    slot.connection()?.call_plain(engine, request, body)
}

/// What `engine` declared in `ProjectAnalysis::project_inputs`, as the component index records it: the option
/// keys naming its directories and side files, and their defaults. `None` when no component hosts
/// `engine`. Read from the index in every build, so a host that never loads the engine still resolves
/// the same directories a run's project check does. `services` replaces the compiled-in index, as
/// a run's context does.
#[must_use]
pub fn engine_project_inputs(services: Option<&ComponentServices>, engine: &str) -> Option<WireProjectInputs> {
    let index: &ComponentIndex = match services.and_then(ComponentServices::index) {
        Some(index) => index,
        None => poly_component_index::index(),
    };
    index
        .engine_descs(engine)
        .next()
        .map(|desc| desc.project_inputs.clone())
}
