//! The pre-plan pass: make every needed component usable, or record why it is not.

use std::collections::BTreeMap;
use std::sync::Arc;

use poly_component_host::{Availability, ComponentEngine, ComponentHost, HostOptions, Unavailable, UnavailableKind};
use poly_component_index::{Component, ComponentIndex};
use poly_component_protocol::{Describe, PROTOCOL_VERSION};
use poly_config::network;
use poly_config::v2::{ComponentInstallPolicy, OnMissing};
use rustc_hash::{FxHashMap, FxHashSet};

#[cfg(feature = "dev-lock")]
use super::seam::LOCK_ENV;
use super::{
    ComponentsReport, MissingComponent, feature_is_linked, needed_components_with_ancestors, selected_components,
    selected_whole_tree_components,
};
use crate::config::Config;
use crate::discover::DiscoveredFile;
use crate::engine::Engine;
use crate::language::Language;
use crate::resolve::ConfigSet;
use crate::runner::RunOptions;

/// Digest shown in the version of an engine whose component has no lock entry.
const NO_LOCK_DIGEST: &str = "0000000000000000";

/// What the pre-plan pass hands the planner: the component engines of every `(config,
/// language)` pair, and the run's account of its components.
#[derive(Default)]
pub(crate) struct ResolvedComponents {
    by_pair: FxHashMap<(usize, Language), Vec<ComponentEngine>>,
    report: ComponentsReport,
}

impl ResolvedComponents {
    /// The component engines that serve `language` under `config_id`: real proxies for usable
    /// components, stand-ins for the rest. Empty for a run that needed no component.
    pub(crate) fn engines(&self, config_id: usize, language: &Language) -> &[ComponentEngine] {
        self.by_pair
            .get(&(config_id, language.clone()))
            .map_or(&[], Vec::as_slice)
    }

    /// The run's account of its components.
    pub(crate) fn report(&self) -> &ComponentsReport {
        &self.report
    }
}

#[cfg(test)]
impl ResolvedComponents {
    /// Components serving one `(config, language)` pair with `engines`, for planner tests.
    pub(crate) fn serving(config_id: usize, language: Language, engines: Vec<ComponentEngine>) -> Self {
        Self {
            by_pair: FxHashMap::from_iter([((config_id, language), engines)]),
            report: ComponentsReport::default(),
        }
    }
}

/// How the host was obtained.
enum Hosted {
    Host(Arc<ComponentHost>, bool),
    /// No host could be built; every component is unavailable with this reason.
    Unavailable(String),
    /// The build embeds no component lock, so nothing can be installed; every component is unavailable
    /// for that reason alone, which `on_missing = "skip"` may turn into skips.
    NoLock(String),
}

/// The error of a build that has no component lock, told apart from a lock that cannot be read.
#[derive(Debug)]
struct NoComponentLock(String);

impl std::fmt::Display for NoComponentLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoComponentLock {}

/// The lock this build embeds (`POLY_COMPONENT_LOCK_FILE` at build time); an error for a build
/// that embeds none.
#[cfg(not(feature = "dev-lock"))]
pub(super) fn component_lock() -> anyhow::Result<String> {
    super::embedded::embedded_lock()
        .map(str::to_owned)
        .ok_or_else(|| NoComponentLock("this build embeds no component lock".to_owned()).into())
}

/// The lock a development build reads from `LOCK_ENV` in place of an embedded one.
#[cfg(feature = "dev-lock")]
pub(super) fn component_lock() -> anyhow::Result<String> {
    let path = std::env::var_os(LOCK_ENV).ok_or_else(|| {
        NoComponentLock(format!(
            "this build embeds no component lock (set {LOCK_ENV} for a development lock)"
        ))
    })?;
    std::fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("cannot read the component lock {path:?}: {e}"))
}

/// The lock a run builds its host from: the file its context names, else the build's own.
fn run_lock(opts: &RunOptions) -> anyhow::Result<String> {
    lock_text(super::seam::run_lock_file(opts))
}

/// The lock at `path`, else the build's own.
pub(super) fn lock_text(path: Option<&std::path::Path>) -> anyhow::Result<String> {
    match path {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("cannot read the component lock {}: {e}", path.display())),
        None => component_lock(),
    }
}

/// A component whose index entry or load is unusable; always blocking, since no policy turns a
/// broken component into a skip.
fn incompatible(name: &str, reason: String) -> MissingComponent {
    MissingComponent {
        name: name.to_owned(),
        kind: UnavailableKind::Incompatible.label().to_owned(),
        reason,
        blocking: true,
    }
}

/// Most components installed at once: each ensure is a download plus a load, so more threads
/// would only contend for the network and the disk.
const MAX_PARALLEL_ENSURES: usize = 4;

/// `host.ensure` for every name, at most [`MAX_PARALLEL_ENSURES`] at a time.
///
/// The answers come back keyed by name and the caller reads them in its own order, so the
/// report and which error is reported first never depend on which install finished first.
fn ensure_all<'a>(
    host: &ComponentHost,
    names: impl Iterator<Item = &'a str>,
    allow_install: bool,
) -> BTreeMap<&'a str, Availability> {
    let names: Vec<&str> = names.collect();
    let workers = names.len().min(MAX_PARALLEL_ENSURES);
    if workers <= 1 {
        return names
            .iter()
            .map(|name| (*name, host.ensure(name, allow_install)))
            .collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let answers = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(name) = names.get(index) else { break };
                    let availability = host.ensure(name, allow_install);
                    answers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(*name, availability);
                }
            });
        }
    });
    answers.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The host a run loads through: the one its context passes, as given, else one built from the
/// embedded lock. A passed host is never sealed: the caller may hand it to another run.
///
/// The host a run builds applies the run's component isolation (ADR 0111): the context's setting
/// when it carries one, else the root config's `[components]`. A passed host keeps how it was
/// built, as ADR 0106 says; the run does not reconfigure it.
fn open_host(opts: &RunOptions, index: &ComponentIndex, components: &poly_config::v2::ComponentsConfig) -> Hosted {
    if let Some(host) = super::seam::run_host(opts) {
        return Hosted::Host(Arc::clone(host), false);
    }
    let isolation = opts
        .context
        .as_deref()
        .and_then(poly_config::RunContext::component_isolation)
        .cloned()
        .unwrap_or_else(|| poly_config::v2::ComponentIsolation::of(components));
    let built = run_lock(opts).and_then(|lock| {
        let mut options = HostOptions::new(lock, super::default_cache_root());
        options.offline = network::offline();
        options.gate_loads = true;
        options.sidecars = super::sidecar_names(index);
        options.isolation = isolation;
        ComponentHost::new(options)
    });
    match built {
        Ok(host) => Hosted::Host(Arc::new(host), true),
        Err(error) if error.is::<NoComponentLock>() => Hosted::NoLock(format!("{error:#}")),
        Err(error) => Hosted::Unavailable(format!("{error:#}")),
    }
}

/// Why `component` is unusable under `hosted`. A build with no lock explains a `download_only`
/// component by what it can do about it; a lock that could not be read keeps its own error, which names
/// the path.
fn no_host(component: &Component, hosted: &Hosted) -> Unavailable {
    let detail = match hosted {
        Hosted::NoLock(_) if component.download_only => not_in_this_build(component),
        Hosted::NoLock(detail) | Hosted::Unavailable(detail) => detail.clone(),
        Hosted::Host(..) => "component was not ensured".to_owned(),
    };
    Unavailable {
        kind: UnavailableKind::Incompatible,
        detail,
    }
}

/// Why a `download_only` component cannot run in a build with no lock: no build links it, and this one
/// cannot download it. The fix is the user's, so it is named: another value of the key that selected it,
/// or a build that downloads components.
fn not_in_this_build(component: &Component) -> String {
    let name = &component.name;
    let alternative = component
        .engines
        .iter()
        .find_map(|desc| desc.selection.as_ref())
        .map(|selection| {
            format!(
                "set `{}` in `[engines.{}]` to another value, or ",
                selection.key, selection.table
            )
        })
        .unwrap_or_default();
    format!(
        "`{name}` is not available in this build: it is never linked into a bundled binary, and this build embeds no \
         component lock to download it; {alternative}use a release build that downloads components"
    )
}

/// What the index says a component's `describe()` must answer. The index carries no component
/// version, so the slot compares only the protocol and the engines.
pub(super) fn expected_describe(component: &Component) -> Describe {
    Describe {
        protocol: PROTOCOL_VERSION,
        component_version: String::new(),
        engines: component.engines.clone(),
    }
}

/// Resolve the components `files` need under `configs`, and the ones the `ancestors` configs need for
/// the languages of `files`.
///
/// This is the only pass that installs anything. It runs before planning and outside the
/// workers, ensures each needed component once, then seals the host it built. The policy is the
/// root config's `[components] install` / `on_missing` (`opts.on_missing` and `opts.install`, when set, win), and `--offline`.
///
/// A component that is not installed because the run is offline or `install = "never"` becomes a
/// stand-in that skips its files (charged to the skip budget); `on_missing = "fail"` still fails
/// the run, through [`ComponentsReport::blocking`]. A component whose install was attempted and
/// failed becomes a stand-in that errors on each of its files.
pub(crate) fn resolve(
    files: &[DiscoveredFile],
    configs: &ConfigSet,
    opts: &RunOptions,
    ancestors: &[usize],
) -> ResolvedComponents {
    let index: &ComponentIndex = super::seam::run_index(opts);
    let needed = needed(index, files, configs, opts, ancestors);
    if needed.components.is_empty() {
        return ResolvedComponents::default();
    }
    hosted_components(needed, configs, opts, index)
}

/// What [`needed`] found: the components, and the `(config, language)` pairs they were selected
/// for, which the planner later asks for their engines.
pub(crate) struct Needed<'a> {
    /// The downloadable components the run needs, in index order.
    pub(crate) components: Vec<&'a Component>,
    pairs: Vec<(usize, Language)>,
    ancestor_pairs: Vec<(usize, Language)>,
}

/// The downloadable components a run of `files` under `configs` needs, the `ancestors` configs'
/// whole-tree components included, in index order: what [`resolve`] installs. Pure: nothing is
/// installed and no host is built.
pub(crate) fn needed<'a>(
    index: &'a ComponentIndex,
    files: &[DiscoveredFile],
    configs: &ConfigSet,
    opts: &RunOptions,
    ancestors: &[usize],
) -> Needed<'a> {
    let mut seen: FxHashSet<(usize, Language)> = FxHashSet::default();
    let mut pairs = Vec::new();
    for file in files {
        let pair = (file.config_id, file.language.clone());
        if seen.insert(pair.clone()) {
            pairs.push(pair);
        }
    }
    // A config at or above a named path is planned for the languages of the run it does not own, so a
    // whole-tree project engine judges the same tree as a run on the project; see `ancestor_pairs`.
    let all: Vec<&Config> = configs.iter().collect();
    let selection = crate::runner::selection::EngineSelection::new(&opts.only, &opts.skip);
    let selected = |name: &str, table: Option<&str>| selection.selects_declared(name, table);
    let owners: FxHashSet<usize> = seen.iter().map(|(id, _)| *id).collect();
    // A config that owns files supersedes a nested config's own whole-tree plan, so it needs the
    // component only where a nested config would otherwise have fetched it.
    let ancestor_pairs: Vec<(usize, Language)> = crate::runner::ancestor_pairs(ancestors, files, &seen)
        .into_iter()
        .filter(|(id, language)| {
            !owners.contains(id)
                || files.iter().any(|file| {
                    file.config_id != *id
                        && file.language == *language
                        && !selected_whole_tree_components(
                            index,
                            all[file.config_id],
                            language,
                            &feature_is_linked,
                            &selected,
                        )
                        .is_empty()
                })
        })
        .collect();
    let components =
        needed_components_with_ancestors(index, &all, &pairs, &ancestor_pairs, &feature_is_linked, &selected);
    Needed {
        components,
        pairs,
        ancestor_pairs,
    }
}

/// [`resolve`] past its pure half: ensure every `needed` component through one host and record
/// its engines, or why it is unusable.
// poly: allow[function-too-long, cyclomatic-complexity] one pass sharing the host and report across all phases
fn hosted_components(
    needed: Needed<'_>,
    configs: &ConfigSet,
    opts: &RunOptions,
    index: &ComponentIndex,
) -> ResolvedComponents {
    let Needed {
        components: needed,
        pairs,
        ancestor_pairs,
    } = needed;
    let selection = crate::runner::selection::EngineSelection::new(&opts.only, &opts.skip);
    let selected = |name: &str, table: Option<&str>| selection.selects_declared(name, table);
    let root = &configs.config(0).components;
    let on_missing = opts.on_missing.unwrap_or(root.on_missing);
    let allow_install = opts.install.unwrap_or(root.install) == ComponentInstallPolicy::Auto;
    let hosted = open_host(opts, index, root);

    let mut report = ComponentsReport::default();
    let mut engines: BTreeMap<&str, Vec<ComponentEngine>> = BTreeMap::new();
    let mut ensured = match &hosted {
        Hosted::Host(host, _) => ensure_all(host, needed.iter().map(|c| c.name.as_str()), allow_install),
        Hosted::Unavailable(_) | Hosted::NoLock(_) => BTreeMap::new(),
    };
    for component in needed {
        let name = component.name.as_str();
        let availability = match &hosted {
            Hosted::Host(..) => ensured
                .remove(name)
                .unwrap_or_else(|| Availability::Unavailable(no_host(component, &hosted))),
            Hosted::Unavailable(_) | Hosted::NoLock(_) => Availability::Unavailable(no_host(component, &hosted)),
        };
        let sha = match &hosted {
            Hosted::Host(host, _) => host.lock_sha256(name),
            Hosted::Unavailable(_) | Hosted::NoLock(_) => None,
        }
        .unwrap_or_else(|| NO_LOCK_DIGEST.to_owned());
        let mut built = Vec::new();
        match &availability {
            Availability::Present | Availability::InstalledNow => {
                report.used.push(name.to_owned());
                if availability == Availability::InstalledNow {
                    tracing::info!(component = name, "installed component");
                    report.installed_now.push(name.to_owned());
                }
                if let Hosted::Host(host, _) = &hosted {
                    let mut first_error = None;
                    for desc in &component.engines {
                        // poly: allow[nesting-too-deep] per-engine error handling accumulates into shared state
                        match host.engine(name, desc, Some(expected_describe(component))) {
                            Ok(engine) => built.push(engine),
                            Err(error) => {
                                let reason = format!("incompatible: {name}: {error:#}");
                                // poly: allow[nesting-too-deep] stub fallback sits inside the engine error arm
                                if let Ok(stub) = ComponentEngine::unavailable_failing(name, desc, &sha, reason.clone())
                                {
                                    built.push(stub);
                                }
                                first_error.get_or_insert(reason);
                            }
                        }
                    }
                    if let Some(reason) = first_error {
                        report.missing.push(incompatible(name, reason));
                    }
                }
            }
            Availability::Unavailable(unavailable) => {
                let reason = unavailable.reason(name);
                let no_lock_skip = matches!(hosted, Hosted::NoLock(_)) && on_missing == OnMissing::Skip;
                let skips = unavailable.kind.allows_skip() || no_lock_skip;
                report.missing.push(MissingComponent {
                    name: name.to_owned(),
                    kind: unavailable.kind.label().to_owned(),
                    reason: reason.clone(),
                    blocking: !(skips && on_missing == OnMissing::Skip),
                });
                for desc in &component.engines {
                    let stub = if skips {
                        ComponentEngine::unavailable_declining(name, desc, &sha, reason.clone())
                    } else {
                        ComponentEngine::unavailable_failing(name, desc, &sha, reason.clone())
                    };
                    match stub {
                        Ok(engine) => built.push(engine),
                        Err(error) => report
                            .missing
                            .push(incompatible(name, format!("incompatible: {name}: {error:#}"))),
                    }
                }
            }
        }
        engines.insert(name, built);
    }
    if let Hosted::Host(host, true) = &hosted {
        host.seal();
    }

    let mut by_pair: FxHashMap<(usize, Language), Vec<ComponentEngine>> = FxHashMap::default();
    let per_pair = pairs.into_iter().map(|pair| (pair, false));
    let whole_tree_only = ancestor_pairs.into_iter().map(|pair| (pair, true));
    for ((config_id, language), whole_tree_only) in per_pair.chain(whole_tree_only) {
        let config = configs.config(config_id);
        let chosen = if whole_tree_only {
            selected_whole_tree_components(index, config, &language, &feature_is_linked, &selected)
        } else {
            selected_components(index, config, &language, &feature_is_linked, &selected)
        };
        let serving: Vec<ComponentEngine> = chosen
            .into_iter()
            .filter_map(|component| engines.get(component.name.as_str()))
            .flatten()
            .filter(|engine| engine.languages().is_empty() || engine.languages().contains(&language))
            .cloned()
            .collect();
        if !serving.is_empty() {
            by_pair.insert((config_id, language), serving);
        }
    }
    ResolvedComponents { by_pair, report }
}

#[cfg(test)]
mod tests {
    use poly_component_index::ComponentKind;

    use super::*;

    fn component(download_only: bool) -> Component {
        Component {
            name: "rbcop".into(),
            kind: ComponentKind::Engines,
            opt_in: false,
            download_only,
            features: vec![],
            engines: vec![],
            lock_sha: None,
        }
    }

    #[test]
    fn a_missing_host_is_explained_by_its_actual_cause() {
        let unreadable = "cannot read the component lock /x/lock.json: gone";
        let cases = [
            (Hosted::NoLock("no lock".into()), true, "embeds no component lock"),
            (Hosted::NoLock("no lock".into()), false, "no lock"),
            (Hosted::Unavailable(unreadable.into()), true, unreadable),
            (Hosted::Unavailable(unreadable.into()), false, unreadable),
        ];
        for (hosted, download_only, expected) in cases {
            let unavailable = no_host(&component(download_only), &hosted);
            assert!(unavailable.detail.contains(expected), "{}", unavailable.detail);
            if matches!(hosted, Hosted::Unavailable(_)) {
                assert!(!unavailable.detail.contains("embeds no component lock"));
            }
        }
    }
}
