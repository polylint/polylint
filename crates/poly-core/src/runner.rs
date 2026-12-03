//! Parallel orchestration (rayon): discover files, route to backends, run with
//! content-hash caching, collect results. Defaults to all logical cores.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};

use crate::config::{Config, Kind};
use crate::discover::{DiscoveredFile, DiscoveryReport, discover_reporting};
use crate::filter::{PerFileIgnores, is_generated_lockfile, match_bases};
use crate::resolve::ConfigSet;
use crate::timings::{self, RunTimings, TimingsReport};
use poly_cache::{CacheStore, LocalDirStore, LogOnceStore, Namespace};
use rayon::prelude::*;
use rustc_hash::FxHashSet;

mod batch;
mod ctx;
mod debug_record;
mod degraded;
mod edits;
mod engine_clock;
mod events;
mod fast;
mod fmt_entry;
mod format_file;
mod generated;
mod kinds;
mod lint_file;
mod lint_pass;
#[cfg(feature = "engine-quality")]
mod metrics;
mod plan;
mod project;
pub(crate) use project::ancestor_pairs;
mod rooted;
mod schedule;
pub(crate) mod selection;
mod served;
mod skips;
mod stop;
mod types;
mod write;

use crate::fingerprint::run_fingerprints as config_fingerprints;
use batch::{LintPrefill, PendingLint, prefill, prefill_lint};
use ctx::{FormatCtx, LintCtx, LintSetup, RunEnv};
pub use degraded::{DegradedTool, MISSING_TOOL_REASON};
use events::EmitPhase;
pub use events::{FileOutcome, Phase, PhaseEvent, RunEvents};
use fast::{FastPath, Replay, Resolution, flush_stat_indexes, log_fast_path};
use format_file::format_one;
use generated::acts_on_generated;
pub use kinds::{DegradedKind, ErrorKind, SkipKind};
use lint_file::lint_one;
#[cfg(feature = "engine-quality")]
pub use metrics::{FileMetrics, MetricsRun, metrics_run};
use plan::{RunPlan, plan_by_config_language, prefetch_tier2_grammars};
use selection::{EngineSelection, validate_selection};
pub use served::project_dir_files;
pub use skips::{
    BINARY_SKIP, COMPONENT_MISSING_SKIP_PREFIX, DISABLED_SKIP_PREFIX, FILTERED_SKIP, GENERATED_SKIP, LOCKFILE_SKIP,
    NEEDS_FILESYSTEM_SKIP, NO_ENGINE_SKIP, NO_LINT_RULES_SKIP_PREFIX, SkippedFile, TOO_LARGE_SKIP_PREFIX,
    is_withdrawal_reason,
};
use skips::{SizeLimits, unmatched_explicit_paths};
use stop::{checkpoint, examined};
// The suppression record lives beside the filters that produce it; re-exported
// here so a consumer reaches it next to `SkippedFile`, the accounting it
// completes.
pub use crate::filter::suppressed::{SuppressedDiagnostic, SuppressionReason};
// Re-exported so `poly_core::runner::LintResult` keeps naming the same type it
// always has: the split below is a file boundary, not an API one.
pub use types::{
    EngineDebug, FormatError, FormatResult, FormatRun, LintError, LintResult, LintRun, RunDebug, RunOptions,
};

/// Minimum engine runtime for which persisting and reloading a cache entry is
/// expected to cost less than recomputing the result.
const MIN_CACHE_DURATION: std::time::Duration = std::time::Duration::from_millis(5);

/// Maximum format passes per file. A formatter is not guaranteed to be
/// idempotent — line-wrap/reflow can shift on a second run (observed with
/// clang-format on `.h`, csharpier on `.cs`, google-java-format on `.java`) —
/// so we re-run the whole engine chain until the content stops changing. Capped
/// to guarantee termination when a backend genuinely oscillates. Without this,
/// a single `poly fmt --fix` could leave a file that a subsequent `poly fmt
/// --check` still reports as unformatted.
const MAX_FORMAT_PASSES: usize = 5;

/// Reason reported when a phase declines to rewrite a file whose header stamps
/// a content hash over its body.
///
/// Narrower than [`GENERATED_SKIP`], and a different kind of decision: that one
/// is the reader's opt-out, this one is a correctness guard poly applies on its
/// own — reformatting a stamped body invalidates the hash, so the generator's
/// verify step reports drift on a file no human touched and the remedy is a
/// regen that discards the formatting. `--fix-generated` is the way out.
const HASH_STAMPED_SKIP: &str = "hash-stamped generated file (pass --fix-generated to format)";

/// Reason recorded when a routed text file cannot be decoded for linting.
const INVALID_UTF8_SKIP: &str = "file is not valid UTF-8; text linting was skipped";

/// Lint all discovered files under `paths`. Returns one [`LintResult`] per file
/// that still has at least one diagnostic. When `fix` is true, each file's
/// available autofixes are applied in place (re-linting until stable) before
/// the remaining, unfixable diagnostics are reported.
pub fn lint(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    fix: bool,
    collect_debug: bool,
) -> anyhow::Result<Vec<LintResult>> {
    Ok(lint_run(paths, config, opts, fix, collect_debug)?.results)
}

/// [`lint`], additionally returning the run-level accounting ([`LintRun`]) a
/// self-qualifying summary needs: how many files were actually linted, and what
/// the exclude set pruned before they were.
pub fn lint_run(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    fix: bool,
    collect_debug: bool,
) -> anyhow::Result<LintRun> {
    crate::engines::forget_run_memos();
    rooted::run(opts, paths, |paths| {
        lint_run_here(paths, config, opts, fix, collect_debug)
    })
}

/// [`lint_run`] on the calling thread's root and pool.
fn lint_run_here(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    fix: bool,
    collect_debug: bool,
) -> anyhow::Result<LintRun> {
    let collected = opts.timings.then(RunTimings::new);
    let run_timings = collected.as_ref();
    configure_pool(opts);
    guard_write_mode("lint --fix", fix)?;
    let planning = EmitPhase::start(opts, Phase::Planning);
    let cache = open_cache(config, opts)?;
    let phase = timings::phase_in(run_timings, "config resolve");
    let configs = build_config_set(paths, config, opts)?;
    // Evaluated once per run, before planning: a source that fails fails the
    // run, and the same packs feed both the engine's options and the runner's
    // per-file ignore defaults.
    let source_packs = source_rule_packs(opts)?;
    let selection = EngineSelection::new(&opts.only, &opts.skip);
    validate_selection(&configs, crate::components::run_index(opts), &opts.only, &opts.skip)?;
    drop(phase);
    checkpoint(|| 0)?;
    let phase = timings::phase_in(run_timings, "discovery");
    let (files, discovery) = discover_run(paths, &configs, opts)?;
    drop(phase);
    checkpoint(|| 0)?;
    let phase = timings::phase_in(run_timings, "planning");
    let plan = plan_by_config_language(
        &files,
        &configs,
        Kind::Lint,
        selection,
        opts,
        &project::ancestor_configs(&configs, paths),
        run_timings,
    )?;
    prefetch_tier2_grammars(&plan);
    drop(phase);
    checkpoint(|| 0)?;
    drop(planning);
    let setup = lint_setup(&configs, paths, opts, source_packs);
    // One relaxed increment per file, so the summary can state how many files
    // were genuinely linted rather than how many were handed to the pipeline.
    // Negligible next to reading and parsing the file it counts.
    let checked = AtomicUsize::new(0);
    let replay = Replay {
        diagnostics: !fix && !collect_debug,
        verdicts: !collect_debug,
    };
    let phase = timings::phase_in(run_timings, "stat index resolve");
    let fast = crate::source_tree::has_filesystem()
        .then(|| {
            FastPath::new(
                &cache,
                Namespace::Lint,
                &plan,
                &|id| u8::from(setup.act_on_generated[id]),
                &setup.size_limits,
                replay,
            )
        })
        .flatten();
    let fast_path = fast.as_ref();
    let resolutions = resolve_all(fast_path, &files);
    drop(phase);
    let phase = timings::phase_in(run_timings, "batch prefill");
    let prefilled = match fast_path {
        Some(_) => lint_prefill(&files, &resolutions, &plan, &setup.size_limits),
        // A tree with no stat identity is never batched: every accelerator here exists to avoid
        // a read that a mem tree answers from memory anyway.
        None => LintPrefill::default(),
    };
    drop(phase);
    checkpoint(|| prefilled.examined.len())?;
    let ctx = LintCtx {
        plan: &plan,
        fix,
        fix_generated: opts.fix_generated,
        unsafe_fixes: opts.unsafe_fixes,
        collect_debug,
        setup: &setup,
        externally_linted: &opts.externally_linted_languages,
        prefilled: &prefilled,
        fast: fast_path,
        timings: run_timings,
        events: opts.events.as_deref(),
    };
    let linting = EmitPhase::start(opts, Phase::Linting);
    let phase = timings::phase_in(run_timings, "per-file loop");
    let (mut linted, errs) = lint_files(&ctx, &files, resolutions, &checked);
    drop(phase);
    drop(linting);
    let phase = timings::phase_in(run_timings, "cache flush");
    flush_stat_indexes(&*cache);
    drop(phase);
    checkpoint(|| {
        examined(
            &prefilled.examined,
            linted
                .iter()
                .map(|result| result.path.as_path())
                .chain(errs.iter().map(|error| error.path.as_path())),
        )
    })?;
    log_fast_path(fast_path, "lint");
    let env = RunEnv {
        paths,
        files: &files,
        configs: &configs,
        opts,
        plan: &plan,
        cache: &cache,
        selection,
    };
    let phase = timings::phase_in(run_timings, "project phase");
    let project_reports = project_phase(&env, &setup, fix, &mut linted);
    drop(phase);
    checkpoint(|| {
        examined(
            &prefilled.examined,
            linted
                .iter()
                .map(|result| result.path.as_path())
                .chain(errs.iter().map(|error| error.path.as_path())),
        )
    })?;
    let reporting = EmitPhase::start(opts, Phase::Reporting);
    let run = assemble_lint_run(
        &env,
        linted,
        errs,
        project_reports,
        checked.into_inner(),
        discovery,
        run_timings.map(RunTimings::report),
    );
    drop(reporting);
    Ok(run)
}

/// The run's host-supplied ast-grep rule packs (ADR 0105), or an empty slice when
/// its context carries no source.
fn source_rule_packs(opts: &RunOptions) -> anyhow::Result<&[poly_config::RulePack]> {
    match &opts.context {
        Some(context) => context.rule_packs(),
        None => Ok(&[]),
    }
}

/// Per-config lint inputs, resolved once per run rather than once per file.
fn lint_setup(
    configs: &ConfigSet,
    paths: &[PathBuf],
    opts: &RunOptions,
    source_packs: &[poly_config::RulePack],
) -> LintSetup {
    // Rule-declared `ignores:` globs (the built-in ast-grep pack's, a
    // host-supplied pack's, plus any a user rule file declares) layer in beneath
    // the config's own `[per-file-ignores]`, resolved once per config rather
    // than per file.
    let ignores: Vec<PerFileIgnores> = configs
        .iter()
        .map(|c| {
            // Host-side, so a core build serving ast-grep from a component drops the same findings.
            let defaults = poly_engine_api::host_hooks::astgrep_rules::default_path_ignores_with_packs(
                &c.rules_dirs,
                source_packs,
                c.rules_builtin_pack,
            );
            PerFileIgnores::compile_with_defaults(&c.per_file_ignores, &defaults)
        })
        .collect();
    // Resolved once per config rather than once per file: `ignore_bases` clones
    // a `PathBuf` per run root, and the answer depends only on the config id.
    let run_bases = match_bases(paths);
    let ignore_bases: Vec<Vec<PathBuf>> = (0..configs.len())
        .map(|config_id| configs.ignore_bases(config_id, &run_bases))
        .collect();
    LintSetup {
        ignores,
        ignore_bases,
        // `[discovery] generated`, resolved once per config and once per run rather
        // than per file. See `generated::acts_on_generated`.
        act_on_generated: acts_on_generated(configs, opts.generated),
        size_limits: SizeLimits::of(configs),
    }
}

/// Stat every file against the fast path; `Unavailable` for all of them when
/// the cache is off.
fn resolve_all<'f>(fast: Option<&FastPath<'f>>, files: &[DiscoveredFile]) -> Vec<Resolution<'f>> {
    files
        .par_iter()
        .map(|f| fast.map_or(Resolution::Unavailable, |fast| fast.resolve(f)))
        .collect()
}

/// The lint-side counterpart of the format prefill: an accelerator only, with
/// the per-file path as the answer for anything it did not cover. A file the
/// stat index already answered is never batched, and a file the index can partly
/// answer is batched only for the engines it cannot.
fn lint_prefill(
    files: &[DiscoveredFile],
    resolutions: &[Resolution],
    plan: &RunPlan,
    limits: &SizeLimits,
) -> LintPrefill {
    let pending: Vec<PendingLint> = files
        .iter()
        .zip(resolutions)
        .filter_map(|(file, resolution)| match resolution {
            Resolution::Hit(_) => None,
            Resolution::Miss(probe) => Some((file, Some(probe))),
            Resolution::Unavailable => Some((file, None)),
        })
        .collect();
    let prefilled = prefill_lint(&pending, plan, limits);
    tracing::debug!(
        prefilled = prefilled.len(),
        files = files.len(),
        "lint batch prefill complete"
    );
    prefilled
}

/// Lint every file in parallel. An engine error is carried, not swallowed:
/// dropping the file here is what let `poly lint` report success on a file it
/// had failed to process.
fn lint_files<'f>(
    ctx: &LintCtx<'_, 'f>,
    files: &[DiscoveredFile],
    resolutions: Vec<Resolution<'f>>,
    checked: &AtomicUsize,
) -> (Vec<LintResult>, Vec<LintError>) {
    let work = schedule::largest_first(files, resolutions);
    let outcomes = schedule::run_each(work, |(f, resolution)| {
        // A stat-index hit is the result cache answering without running an
        // engine; every other outcome below reads the file.
        let from_cache = matches!(resolution, Resolution::Hit(_));
        match lint_one(ctx, f, resolution) {
            Ok(result) => {
                let outcome = match result.skipped.as_deref() {
                    Some(reason) => FileOutcome::Skipped(reason),
                    None if from_cache => FileOutcome::Cached,
                    None => FileOutcome::Checked,
                };
                events::file_done(ctx.events, &f.path, outcome);
                // A file no backend has rules for is not part of the linted
                // count: it was routed and read, but nothing in the run knew
                // its language, so counting it is the claim this fix removes.
                if result.skipped.is_none() {
                    checked.fetch_add(1, Ordering::Relaxed);
                }
                Ok(result)
            }
            Err(error) => {
                events::file_done(ctx.events, &f.path, FileOutcome::Errored);
                Err(LintError {
                    path: f.path.clone(),
                    message: format!("{error:#}"),
                })
            }
        }
    });
    split_outcomes(outcomes)
}

/// Separate the per-file loop's successes from its failures.
fn split_outcomes<T, E>(outcomes: Vec<Result<T, E>>) -> (Vec<T>, Vec<E>) {
    let mut oks = Vec::with_capacity(outcomes.len());
    let mut errs = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(value) => oks.push(value),
            Err(error) => errs.push(error),
        }
    }
    (oks, errs)
}

/// Whole-project engines run after the per-file tier, on the files as the fix passes left them,
/// and their findings join the per-file results before anything is counted or sorted.
fn project_phase(
    env: &RunEnv,
    setup: &LintSetup,
    fix: bool,
    linted: &mut Vec<LintResult>,
) -> (Vec<LintError>, Vec<SkippedFile>) {
    let inputs = project::RunInputs::new(
        env.configs,
        &setup.act_on_generated,
        env.paths,
        env.opts,
        (&setup.ignores, &setup.ignore_bases),
    );
    if !crate::source_tree::has_filesystem() {
        // A project check answers a question about a whole tree on disk — the files a module
        // imports, the inputs its engine names. None of that exists in a mem tree, so the phase
        // does not run, and every file a planned check would have covered is reported (ADR 0102).
        return (
            Vec::new(),
            project::skipped_without_filesystem(env.files, &inputs, env.selection, env.plan.resolved_components()),
        );
    }
    let fix_mode = project::FixMode {
        apply: fix,
        generated: env.opts.fix_generated,
        unsafe_fixes: env.opts.unsafe_fixes,
    };
    project::run_and_merge(
        linted,
        env.files,
        &inputs,
        env.selection,
        env.cache,
        env.plan.resolved_components(),
        fix_mode,
    )
}

/// Sort, count and fold the per-file and project-phase outcomes into the run's
/// report.
fn assemble_lint_run(
    env: &RunEnv,
    mut linted: Vec<LintResult>,
    mut errors: Vec<LintError>,
    (project_errors, project_skips): (Vec<LintError>, Vec<SkippedFile>),
    checked: usize,
    discovery: DiscoveryReport,
    timings: Option<TimingsReport>,
) -> LintRun {
    // Findings stream here rather than in the per-file loop: this is after every
    // suppression and after the project phase merged its own, and before either
    // sort below decides the order they are reported in.
    let sink = env.opts.events.as_deref();
    for result in &linted {
        events::diagnostics(sink, &result.path, &result.diagnostics);
    }
    linted.sort_by(|a, b| a.path.cmp(&b.path));
    for result in &mut linted {
        crate::filter::sort_diagnostics(&mut result.diagnostics);
    }
    crate::finding_ids::stamp(&mut linted, env.opts.root.as_deref());
    // Taken before the filter below, which keeps only files with something to
    // report: a skipped file has nothing to report and would be dropped, which
    // is how it became invisible in the first place.
    let mut skipped: Vec<SkippedFile> = linted
        .iter()
        .filter_map(|result| {
            result.skipped.as_ref().map(|reason| SkippedFile {
                path: result.path.clone(),
                reason: reason.clone(),
            })
        })
        .collect();
    // Taken here for the same reason `skipped` is: a file whose every finding
    // was suppressed has nothing left to report and is dropped by the filter
    // below, which is exactly the file whose suppressions a reader most needs.
    let mut suppressed: Vec<SuppressedDiagnostic> = linted
        .iter()
        .flat_map(|result| result.suppressed.iter().cloned())
        .collect();
    if !env.opts.show_suppressed {
        suppressed
            .iter_mut()
            .for_each(SuppressedDiagnostic::summarize_default_exclusion);
    }
    // A fully fixed file has no diagnostics left, but dropping it here is
    // what made `--fix` silent about the files it rewrote: keep it so the
    // summary — and the JSON payload — can report the fixes.
    let (config_fingerprints, config_index) = config_fingerprints(env.configs, env.opts);
    let results: Vec<LintResult> = linted
        .into_iter()
        .filter(|r| !r.diagnostics.is_empty() || r.fixed > 0)
        .map(|mut r| {
            r.config = config_index[r.config];
            r
        })
        .collect();
    errors.extend(project_errors);
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    for error in &errors {
        tracing::debug!(path = %error.path.display(), "lint failed: {}", error.message);
    }
    skipped.extend(project_skips);
    add_unmatched_paths(env, &mut skipped);
    // A file no backend held rules for stays in: a missing `shellcheck` is why a shell script has none.
    let unhandled: FxHashSet<&std::path::Path> = errors
        .iter()
        .map(|error| error.path.as_path())
        .chain(
            skipped
                .iter()
                .filter(|skip| !skip.reason.starts_with(NO_LINT_RULES_SKIP_PREFIX))
                .map(|skip| skip.path.as_path()),
        )
        .collect();
    let degraded = degraded::degraded_tools(env.files, env.plan, &unhandled);
    for tool in &degraded {
        events::degraded(sink, tool);
    }
    LintRun {
        results,
        configs: config_fingerprints,
        errors,
        checked,
        skipped,
        suppressed,
        degraded,
        discovery,
        components: env.plan.components().clone(),
        timings,
    }
}

/// Append the paths the caller named that no engine covers, so a strict-mode
/// check and the summary read one list.
fn add_unmatched_paths(env: &RunEnv, skipped: &mut Vec<SkippedFile>) {
    let unmatched = unmatched_explicit_paths(
        env.paths,
        env.files,
        env.plan,
        env.configs,
        &env.opts.exclude,
        env.opts.force_exclude,
        skipped,
    );
    skipped.extend(unmatched);
}

/// Build the run's [`ConfigSet`]: a single explicit config (`--config`) bypasses
/// hierarchical resolution; otherwise `config` is the root and the walked paths
/// are scanned for nested `poly.toml` files (ADR 0018).
/// Whether a run over `paths` under `config` and `opts` would serve any engine from a
/// downloadable component, rather than only from engines linked into this binary.
///
/// The same answer the run's own component pass computes (config resolution, discovery and the
/// needed-component selection, the configs above the named paths included), evaluated at
/// [`RunOptions::root`] when one is set; nothing is installed and no host is built. A run rooted
/// away from the process directory asks it first: a component engine runs inside its own copy of
/// the engine API, which never sees the root (ADR 0073).
///
/// # Errors
///
/// When the configs under `paths` cannot be resolved.
pub fn needs_components(paths: &[PathBuf], config: &Config, opts: &RunOptions) -> anyhow::Result<bool> {
    rooted::probe(opts, paths, |paths| {
        let configs = build_config_set(paths, config, opts)?;
        let (files, _) = discover_reporting(paths, &configs, &opts.exclude, opts.force_exclude);
        let ancestors = project::ancestor_configs(&configs, paths);
        let index = crate::components::run_index(opts);
        let needed = crate::components::needed(index, &files, &configs, opts, &ancestors);
        Ok(!needed.components.is_empty())
    })
}

fn build_config_set(paths: &[PathBuf], config: &Config, opts: &RunOptions) -> anyhow::Result<ConfigSet> {
    if opts.explicit_config {
        return Ok(ConfigSet::single(config.clone()));
    }
    if !crate::source_tree::has_filesystem() {
        let resolver: &dyn poly_config::BaseConfigResolver = match &opts.config_resolver {
            Some(resolver) => resolver.as_ref(),
            None => &poly_config::LocalPathResolver,
        };
        return crate::source_tree::with_current(|tree| {
            ConfigSet::build_from_tree(paths, config.clone(), resolver, tree)
        });
    }
    if let Some(resolver) = &opts.config_resolver {
        ConfigSet::build_with(paths, config.clone(), resolver.as_ref())
    } else {
        ConfigSet::build(paths, config.clone())
    }
}

/// Discovery through the run's tree: the filesystem pipeline unchanged, or — for a tree with no
/// filesystem — its own listing, with each file's governing config assigned here because the run,
/// not the tree, owns the [`ConfigSet`] (ADR 0102).
fn discover_run(
    paths: &[PathBuf],
    configs: &ConfigSet,
    opts: &RunOptions,
) -> anyhow::Result<(Vec<DiscoveredFile>, DiscoveryReport)> {
    if crate::source_tree::has_filesystem() {
        return Ok(discover_reporting(paths, configs, &opts.exclude, opts.force_exclude));
    }
    let mut files = crate::source_tree::with_current(|tree| tree.list(paths))?;
    for file in &mut files {
        file.config_id = configs.config_id_for(&file.path);
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((files, DiscoveryReport::default()))
}

/// Refuse a writing run over a tree that cannot take the write, rather than sending
/// `write_atomic_if_unchanged` at a path that belongs to the real filesystem.
fn guard_write_mode(mode: &str, writing: bool) -> anyhow::Result<()> {
    if writing && !crate::source_tree::has_filesystem() {
        anyhow::bail!(
            "`{mode}` cannot rewrite an in-memory source tree (ADR 0102); rerun without the write flag, \
             or apply the changes the dry run reports yourself"
        );
    }
    Ok(())
}

/// Format all discovered files under `paths`. When `write` is true, changed
/// files are rewritten atomically; otherwise this is a dry run (`--check`).
pub fn format(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    write: bool,
    collect_debug: bool,
) -> anyhow::Result<Vec<FormatResult>> {
    Ok(format_run(paths, config, opts, write, collect_debug)?.results)
}

/// [`format()`], additionally returning the run-level accounting ([`FormatRun`])
/// a self-qualifying summary needs: what the exclude set pruned before the
/// discovered files were formatted.
pub fn format_run(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    write: bool,
    collect_debug: bool,
) -> anyhow::Result<FormatRun> {
    crate::engines::forget_run_memos();
    rooted::run(opts, paths, |paths| {
        format_run_here(paths, config, opts, write, collect_debug)
    })
}

/// [`format_run`] on the calling thread's root and pool.
fn format_run_here(
    paths: &[PathBuf],
    config: &Config,
    opts: &RunOptions,
    write: bool,
    collect_debug: bool,
) -> anyhow::Result<FormatRun> {
    let collected = opts.timings.then(RunTimings::new);
    let run_timings = collected.as_ref();
    configure_pool(opts);
    guard_write_mode("format --fix", write)?;
    let planning = EmitPhase::start(opts, Phase::Planning);
    let cache = open_cache(config, opts)?;
    let explicit: FxHashSet<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
    let phase = timings::phase_in(run_timings, "config resolve");
    let configs = build_config_set(paths, config, opts)?;
    let selection = EngineSelection::new(&opts.only, &opts.skip);
    validate_selection(&configs, crate::components::run_index(opts), &opts.only, &opts.skip)?;
    drop(phase);
    checkpoint(|| 0)?;
    let phase = timings::phase_in(run_timings, "discovery");
    let (discovered, discovery) = discover_run(paths, &configs, opts)?;
    let files: Vec<DiscoveredFile> = discovered
        .into_iter()
        .filter(|f| explicit.contains(f.path.as_path()) || !is_generated_lockfile(&f.path))
        .collect();
    drop(phase);
    checkpoint(|| 0)?;
    let phase = timings::phase_in(run_timings, "planning");
    let plan = plan_by_config_language(&files, &configs, Kind::Format, selection, opts, &[], run_timings)?;
    prefetch_tier2_grammars(&plan);
    drop(phase);
    checkpoint(|| 0)?;
    drop(planning);
    // Same key, same resolution, same phase-agnostic answer as `lint_run`.
    let act_on_generated = acts_on_generated(&configs, opts.generated);
    let size_limits = SizeLimits::of(&configs);
    // Batch-capable formatters run once over many files here, before the loop.
    // Whatever this produces is an accelerator only: every filter below still
    // runs, and a file with no entry simply takes the per-file path (ADR 0033).
    let phase = timings::phase_in(run_timings, "stat index resolve");
    let fast = crate::source_tree::has_filesystem()
        .then(|| {
            FastPath::new(
                &cache,
                Namespace::Fmt,
                &plan,
                &|id| u8::from(act_on_generated[id]) | u8::from(opts.fix_generated) << 1,
                &size_limits,
                Replay {
                    diagnostics: false,
                    verdicts: !collect_debug,
                },
            )
        })
        .flatten();
    let fast_path = fast.as_ref();
    let resolutions = resolve_all(fast_path, &files);
    drop(phase);
    let phase = timings::phase_in(run_timings, "batch prefill");
    let prefilled = match fast_path {
        Some(_) => format_prefill(&files, &resolutions, &plan, &cache, &size_limits),
        None => batch::BatchPrefill::default(),
    };
    drop(phase);
    checkpoint(|| prefilled.examined.len())?;
    let ctx = FormatCtx {
        plan: &plan,
        cache: &cache,
        write,
        fix_generated: opts.fix_generated,
        collect_debug,
        act_on_generated: &act_on_generated,
        limits: &size_limits,
        prefilled: &prefilled,
        fast: fast_path,
        timings: run_timings,
        events: opts.events.as_deref(),
    };
    let formatting = EmitPhase::start(opts, Phase::Formatting);
    let phase = timings::phase_in(run_timings, "per-file loop");
    let (results, errors) = format_files(&ctx, &files, resolutions);
    drop(phase);
    drop(formatting);
    let phase = timings::phase_in(run_timings, "cache flush");
    flush_stat_indexes(&*cache);
    drop(phase);
    checkpoint(|| {
        examined(
            &prefilled.examined,
            results
                .iter()
                .map(|result| result.path.as_path())
                .chain(errors.iter().map(|error| error.path.as_path())),
        )
    })?;
    log_fast_path(fast_path, "format");
    let env = RunEnv {
        paths,
        files: &files,
        configs: &configs,
        opts,
        plan: &plan,
        cache: &cache,
        selection,
    };
    let reporting = EmitPhase::start(opts, Phase::Reporting);
    let run = assemble_format_run(&env, results, errors, discovery, run_timings.map(RunTimings::report));
    drop(reporting);
    Ok(run)
}

/// Run the batch-capable formatters over the files the stat index did not answer.
fn format_prefill(
    files: &[DiscoveredFile],
    resolutions: &[Resolution],
    plan: &RunPlan,
    cache: &dyn CacheStore,
    limits: &SizeLimits,
) -> batch::BatchPrefill {
    let unresolved: Vec<DiscoveredFile> = files
        .iter()
        .zip(resolutions)
        .filter(|(_, resolution)| !matches!(resolution, Resolution::Hit(_)))
        .map(|(f, _)| f.clone())
        .collect();
    let prefilled = prefill(&unresolved, plan, cache, limits);
    tracing::debug!(
        prefilled = prefilled.len(),
        files = files.len(),
        "batch prefill complete"
    );
    prefilled
}

/// Format every file in parallel. An engine error is carried, not swallowed:
/// dropping the file here is what let `poly fmt --check` report success on a
/// file it could not parse.
fn format_files<'f>(
    ctx: &FormatCtx<'_, 'f>,
    files: &[DiscoveredFile],
    resolutions: Vec<Resolution<'f>>,
) -> (Vec<FormatResult>, Vec<FormatError>) {
    let work = schedule::largest_first(files, resolutions);
    let outcomes = schedule::run_each(work, |(f, resolution)| {
        // A stat-index hit is the result cache answering without running an
        // engine; every other outcome below reads the file.
        let from_cache = matches!(resolution, Resolution::Hit(_));
        match format_one(ctx, f, resolution) {
            Ok(result) => {
                let outcome = match result.skipped.as_deref() {
                    Some(reason) => FileOutcome::Skipped(reason),
                    None if from_cache => FileOutcome::Cached,
                    None => FileOutcome::Checked,
                };
                events::file_done(ctx.events, &f.path, outcome);
                Ok(result)
            }
            Err(error) => {
                events::file_done(ctx.events, &f.path, FileOutcome::Errored);
                Err(FormatError {
                    path: f.path.clone(),
                    message: format!("{error:#}"),
                })
            }
        }
    });
    split_outcomes(outcomes)
}

fn assemble_format_run(
    env: &RunEnv,
    mut results: Vec<FormatResult>,
    mut errors: Vec<FormatError>,
    discovery: DiscoveryReport,
    timings: Option<TimingsReport>,
) -> FormatRun {
    results.sort_by(|a, b| a.path.cmp(&b.path));
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    for error in &errors {
        tracing::debug!(path = %error.path.display(), "format failed: {}", error.message);
    }
    // Declined files first (they are already sorted by path), then the paths the
    // caller named that no engine covers — one list, so a strict-mode check and
    // the summary do not have to know which kind they are looking at.
    let mut skipped: Vec<SkippedFile> = results
        .iter()
        .filter_map(|result| {
            result.skipped.as_ref().map(|reason| SkippedFile {
                path: result.path.clone(),
                reason: reason.clone(),
            })
        })
        .collect();
    add_unmatched_paths(env, &mut skipped);
    // Mirrors the lint side: a file every backend declined was read, not
    // inspected, so it is not part of what the run claims to have formatted.
    let checked = results.iter().filter(|result| result.skipped.is_none()).count();
    let (config_fingerprints, config_index) = config_fingerprints(env.configs, env.opts);
    for result in &mut results {
        result.config = config_index[result.config];
    }
    let unhandled: FxHashSet<&std::path::Path> = errors
        .iter()
        .map(|error| error.path.as_path())
        .chain(skipped.iter().map(|skip| skip.path.as_path()))
        .collect();
    let degraded = degraded::degraded_tools(env.files, env.plan, &unhandled);
    for tool in &degraded {
        events::degraded(env.opts.events.as_deref(), tool);
    }
    FormatRun {
        results,
        checked,
        configs: config_fingerprints,
        errors,
        skipped,
        degraded,
        discovery,
        components: env.plan.components().clone(),
        timings,
    }
}

fn digest_if_enabled<T>(cache: &dyn CacheStore, compute: impl FnOnce() -> T) -> Option<T> {
    cache.enabled().then(compute)
}

fn should_cache_result(elapsed: std::time::Duration) -> bool {
    elapsed >= MIN_CACHE_DURATION
}

/// Drive `run_pass` (one full format-engine chain over the content) to a fixed
/// point: re-run it until the output stops changing, bounded by
/// [`MAX_FORMAT_PASSES`] so a genuinely oscillating backend still terminates.
///
/// The first pass receives `record_debug == true`; every retry receives `false`
/// so per-engine debug counts reflect a single logical run. A run that is already
/// stable costs exactly one pass; each additional pass only happens when the
/// previous one changed the content (so `poly fmt --fix` is a fixed point and a
/// following `poly fmt --check` is clean).
///
/// Returns the content and **whether it actually settled**. Exhausting the cap
/// is not a detail to swallow: it means the file was left still changing, so the
/// `--fix`-then-`--check` guarantee above does not hold for it, and reporting
/// the file as formatted would be claiming something the run did not do.
fn format_to_fixed_point<F>(initial: Arc<str>, mut run_pass: F) -> anyhow::Result<(Arc<str>, bool)>
where
    F: FnMut(&Arc<str>, bool) -> anyhow::Result<Arc<str>>,
{
    let mut current = initial;
    for pass in 0..MAX_FORMAT_PASSES {
        let next = run_pass(&current, pass == 0)?;
        let stable = *next == *current;
        current = next;
        if stable {
            return Ok((current, true));
        }
    }
    Ok((current, false))
}

/// Stack size for rayon worker threads, in bytes (16 MiB).
///
/// rayon workers default to Rust's spawned-thread stack of 2 MiB, but the
/// per-file engines run recursive-descent parsers/formatters (oxc, mago,
/// markup_fmt, the tree-sitter reindent) whose recursion depth tracks source
/// nesting. On real-world files that 2 MiB is not enough and a worker overflows
/// its stack — an uncatchable abort that takes down the whole run. The process
/// main thread already gets 8 MiB (which is why single-file, inline runs never
/// crashed); we give workers a generous 16 MiB so a deeply nested file degrades
/// to a normal result instead of aborting.
const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

static POOL_JOBS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Whether this process installed its own global pool. `build_global` fails when a host already
/// did, and that pool's size is not ours to claim.
static POOL_OURS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The result store of the run: the one the caller supplied in [`RunOptions::cache_store`], unless
/// the cache is off (`--no-cache`, `[cache] enabled = false`); else the local directory cache,
/// at `[cache] dir` when the config names one and otherwise at the cache of the run's root, the
/// process working directory or the root [`rooted`] entered (a child started there would have
/// opened that one).
fn open_cache(config: &Config, opts: &RunOptions) -> anyhow::Result<Arc<dyn CacheStore>> {
    let enabled = !opts.no_cache && config.cache_enabled;
    if enabled && let Some(store) = &opts.cache_store {
        return Ok(Arc::new(LogOnceStore::new(Arc::clone(store))));
    }
    let start = match poly_engine_api::run_root::get() {
        Some(root) => root.to_path_buf(),
        None => std::env::current_dir().map_err(|e| anyhow::anyhow!("could not read current directory: {e}"))?,
    };
    Ok(Arc::new(LocalDirStore::open_for_run(
        config.cache_dir.as_deref(),
        &start,
        enabled,
    )?))
}

/// Size the global pool once. A rooted run brings a pool of its own ([`rooted`]).
fn configure_pool(opts: &RunOptions) {
    if !rooted::owns_pool(opts) {
        ensure_global_pool(poly_config::sandbox::effective_jobs(opts.jobs));
    }
}

/// Size the global pool once, for `jobs`, and say whether a run that asked for `jobs` may use it.
///
/// The first unrooted run sizes the process's global pool. A later run with a different `jobs`
/// cannot resize it, so it gets a pool of its own ([`rooted`]) rather than having its request
/// silently ignored. `POLY_JOBS` has already been applied to `jobs` by the caller.
pub(super) fn ensure_global_pool(jobs: Option<usize>) -> bool {
    static INIT: Once = Once::new();
    static WARNED: Once = Once::new();
    if INIT.is_completed() && jobs.unwrap_or(0) != POOL_JOBS.load(Ordering::Relaxed) {
        WARNED.call_once(|| tracing::debug!(?jobs, "the worker pool is already sized; `jobs` is ignored"));
    }
    INIT.call_once(|| {
        POOL_JOBS.store(jobs.unwrap_or(0), Ordering::Release);
        let mut builder = rayon::ThreadPoolBuilder::new().stack_size(WORKER_STACK_SIZE);
        if let Some(n) = jobs
            && n > 0
        {
            builder = builder.num_threads(n);
        }
        // A host that already built the process pool makes this fail; its size is whatever the host
        // chose, so the request cannot be honoured and the run gets a pool of its own.
        POOL_OURS.store(builder.build_global().is_ok(), Ordering::Release);
    });
    POOL_OURS.load(Ordering::Acquire) && POOL_JOBS.load(Ordering::Acquire) == jobs.unwrap_or(0)
}

// These tests lint real Python/JS/... sources, so they need every engine family.
#[cfg(all(test, feature = "all-engines"))]
mod tests;
