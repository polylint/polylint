//! Resolving a run's paths, config and run options before the pipeline starts.
//!
//! `poly lint`, `poly fmt` and `poly metrics` share this so a flag behaves the same whichever
//! subcommand reads it, and `poly lint` can hand the parsed [`poly_config::PolyConfig`] to the
//! whole-project phase without parsing the same file twice.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use poly_config::BaseConfigResolver;
use poly_core::{Config, RunOptions};
use poly_frontend_api::wire::{InstallMode, OnMissingMode, RunRequest};
use poly_host_services::run::run_options;

use crate::config_sources::{self, RemoteExtendsResolver};
use crate::global::OnMissing;
use crate::missing_paths::reject_missing_paths;
use crate::{CommonArgs, EXIT_NOT_VERIFIED, changed_since, global, timings};

/// The shared [`RunRequest`] these flags stand for. `poly_host_services::run::run_options`
/// turns it into the run options, the same way it does for an MCP `check` or `fix` call, so a
/// flag behaves identically on both surfaces (`tests/mcp_flag_coverage.rs` fails on a flag
/// that is neither mapped here nor excluded with a reason).
pub(crate) fn run_request(common: &CommonArgs) -> RunRequest {
    RunRequest {
        // The CLI keeps its paths as `PathBuf`s; a non-UTF-8 path must not be re-spelled.
        paths: Vec::new(),
        exclude: common.exclude.clone(),
        config: global().config.as_ref().map(|path| path.display().to_string()),
        include_excluded: common.include_excluded,
        only: common.only.clone(),
        skip: common.skip.clone(),
        max_skips: if common.deny_skips { Some(0) } else { common.max_skips },
        // `[components] install` and `--offline` decide; the CLI has no per-run override.
        install: InstallMode::Config,
        on_missing: common.on_missing.map(|action| match action {
            OnMissing::Fail => OnMissingMode::Fail,
            OnMissing::Skip => OnMissingMode::Skip,
        }),
        no_cache: common.no_cache,
        jobs: common.jobs,
        fix_generated: common.fix_generated,
        show_suppressed: common.show_suppressed,
        unsafe_fixes: false,
        debug: global().debug,
    }
}

/// Resolve paths, load config, and build run options; on config failure return
/// the exit code to propagate.
pub(crate) fn prepare(common: &CommonArgs) -> Result<(Vec<PathBuf>, Config, RunOptions), ExitCode> {
    prepare_with_poly(common).map(|(paths, config, opts, _)| (paths, config, opts))
}

/// [`prepare`], also handing back the parsed [`poly_config::PolyConfig`] so a
/// caller that needs the `[hooks]`/`[workspace]` sections does not parse the
/// same file again.
pub(crate) fn prepare_with_poly(
    common: &CommonArgs,
) -> Result<(Vec<PathBuf>, Config, RunOptions, poly_config::PolyConfig), ExitCode> {
    // `--changed-since` narrows a run to the paths a revision range touched; a named path list
    // still wins over it, which is what the caller typed. `None` means no path was named and the
    // run covers the whole tree; an empty `Some` is a real answer — the range changed nothing —
    // and must stay empty instead of widening to everything.
    let named = match changed_since::selected_paths(common)? {
        Some(changed) if common.paths.is_empty() => Some(changed),
        _ if common.paths.is_empty() => None,
        _ => Some(common.paths.clone()),
    };
    let (paths, config, mut opts, poly_config) = prepare_request(named.as_deref(), &common.set, run_request(common))?;
    // `--set discovery.generated=…` reaches every config through `poly_config`, so `generated`
    // stays unset here; `externally_linted_languages` is filled in by `run_lint` once it knows
    // whether the whole-project phase runs.
    opts.timings = timings::requested(common);
    Ok((paths, config, opts, poly_config))
}

/// The paths a run covers (the current directory when `named` is `None`), the loaded config and the
/// run options `request` stands for, with the `--set` overrides in `sets` installed. An empty
/// `Some` covers nothing, which is how a `--changed-since` range that changed nothing stays empty.
/// On a missing path, a bad override or a config failure, the exit code to propagate.
pub(crate) fn prepare_request(
    named: Option<&[PathBuf]>,
    sets: &[String],
    request: RunRequest,
) -> Result<(Vec<PathBuf>, Config, RunOptions, poly_config::PolyConfig), ExitCode> {
    let paths = match named {
        Some(named) => named.to_vec(),
        None => vec![PathBuf::from(".")],
    };
    reject_missing_paths(&paths)?;
    install_set_overrides(sets)?;
    // Build the remote `extends` resolver rooted at the repository so both the
    // top-level load and the runner's nested-config resolution honor shared bases.
    let resolver = match config_sources::repo_root().and_then(|root| RemoteExtendsResolver::new(&root)) {
        Ok(resolver) => std::sync::Arc::new(resolver),
        Err(e) => {
            eprintln!("error: failed to prepare config resolver: {e:#}");
            return Err(ExitCode::from(2));
        }
    };
    let poly_config = match load_poly_config(global().config.as_deref(), resolver.as_ref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: failed to load config: {e:#}");
            return Err(ExitCode::from(2));
        }
    };
    let config = Config::from(poly_config.clone());
    let resolver: std::sync::Arc<dyn BaseConfigResolver> = resolver;
    let opts = run_options(&request, &config, Some(resolver));
    Ok((paths, config, opts, poly_config))
}

/// Parse every `--set KEY=VALUE` and install the merged layer so each config
/// loaded afterwards — the root one and the runner's nested ones — sees it.
fn install_set_overrides(sets: &[String]) -> Result<(), ExitCode> {
    let mut layers = Vec::with_capacity(sets.len());
    for arg in sets {
        match poly_config::parse_set(arg) {
            Ok(layer) => layers.push(layer),
            Err(e) => {
                eprintln!("error: --set: {e:#}");
                return Err(ExitCode::from(EXIT_NOT_VERIFIED));
            }
        }
    }
    poly_config::set_run_overrides(layers);
    Ok(())
}

/// Whether any path argument names the directory poly is running in — i.e. the
/// caller asked for the whole project rather than a subset of it.
///
/// `poly lint .` is the ordinary way to say "lint everything", so it must behave
/// like `poly lint` with no arguments. Compared canonically so `.`, `./`, an
/// absolute path to the same directory, and `$PWD` all agree; a path that cannot
/// be canonicalized is simply not the root, which errs toward the narrower,
/// cheaper run rather than silently escalating.
pub(crate) fn any_path_is_workspace_root(paths: &[PathBuf]) -> bool {
    let Ok(cwd) = std::env::current_dir().and_then(|p| p.canonicalize()) else {
        return false;
    };
    paths
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .any(|path| path == cwd)
}

pub(crate) fn load_poly_config(
    explicit: Option<&Path>,
    resolver: &dyn BaseConfigResolver,
) -> anyhow::Result<poly_config::PolyConfig> {
    match explicit {
        Some(p) => Ok(poly_config::PolyConfig::load_file_with(p, resolver)?),
        None => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            Ok(poly_config::PolyConfig::load_with(&cwd, resolver)?)
        }
    }
}
