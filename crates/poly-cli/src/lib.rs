//! Shared implementation behind the `poly` CLI.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use poly_config::BaseConfigResolver;
use poly_core::{Config, RunOptions, Severity, Verbosity, report};
use poly_frontend_api::wire::{InstallMode, OnMissingMode, RunRequest};
use poly_host_services::run::{Gate, Verdict, over_budget, run_options};

use crate::component_notes::report_blocking_components;
use crate::config_sources::RemoteExtendsResolver;
use crate::missing_paths::reject_missing_paths;

pub mod adr_cmd;
pub mod auto_lock;
pub mod cache_cmd;
mod changed_since;
pub mod cli;
pub mod commit;
mod component_notes;
pub mod components_cmd;
pub mod config_cmd;
pub mod config_sources;
pub mod doctor;
pub mod fetch_cmd;
pub mod global;
pub mod hooks;
pub mod lock_cmd;
pub mod mcp_cmd;
pub mod metrics_cmd;
pub mod migrate;
mod missing_paths;
pub mod polylock;
pub mod progress;
pub mod remote;
pub mod rules_cmd;
mod timings;
pub mod trust_cmd;
pub mod workspace_phase;

pub use adr_cmd::{AdrArgs, run_adr};
pub use cache_cmd::{CacheArgs, run_cache};
pub use commit::{CommitArgs, run_commit_lint};
pub use components_cmd::{ComponentsArgs, run_components};
pub use config_cmd::{ConfigArgs, run_config};
pub use doctor::{DoctorArgs, run_doctor};
pub use fetch_cmd::{FetchArgs, run_fetch};
pub use global::{ColorChoice, GlobalArgs, OnMissing, global, offline};
pub use hooks::{HooksArgs, run_hooks};
pub use lock_cmd::{LockArgs, run_lock};
pub use mcp_cmd::run_mcp;
pub use metrics_cmd::{MetricsArgs, run_metrics};
pub use migrate::{MigrateArgs, run_migrate};
pub use poly_host_services::workspace_coverage;
pub use rules_cmd::{RulesArgs, run_rules};
pub use trust_cmd::{TrustArgs, run_trust};

/// Install the process-wide `tracing` subscriber for the CLI binaries at the
/// default verbosity (info-level poly notices). Equivalent to
/// [`init_logging_with(false)`](init_logging_with).
pub fn init_logging() {
    init_logging_with(false);
}

/// Install the process-wide `tracing` subscriber for the CLI binaries.
///
/// Idempotent (first call wins; safe to call from every entry point). Logs to
/// **stderr** so they never pollute `--format json` on stdout. The default
/// filter surfaces poly's own info-level notices — e.g. the "toolchain not
/// found; using the generic tier" fallback — while keeping dependencies quiet.
/// When `debug` is set, the poly crates are widened to `debug` level. `RUST_LOG`
/// always overrides either default.
///
/// Because the subscriber is first-call-wins, callers that honor `--debug` must
/// invoke this **after** argument parsing — see the binary entry points.
pub fn init_logging_with(debug: bool) {
    init_logging_at(debug, false);
}

/// [`init_logging_with`], also honoring `--quiet`: the poly crates drop to
/// warn-only, so info notices such as a recipe tool's download and progress
/// notes are not printed. Warnings and errors still are.
pub fn init_logging_at(debug: bool, quiet: bool) {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        let directives = if debug {
            "warn,poly_core=debug,poly_hooks=debug,poly_cache=debug,poly_cli=debug"
        } else if quiet {
            "warn"
        } else {
            "warn,poly_core=info,poly_hooks=info,poly_cache=info,poly_cli=info"
        };
        EnvFilter::new(directives)
    });
    let ansi = log_ansi(
        global().color,
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        std::env::var_os("NO_COLOR").is_some(),
    );
    let _ = fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(ansi)
        .with_writer(progress::LogWriter)
        .try_init();
}

/// Whether log lines on stderr carry ANSI styling.
///
/// The subscriber styles unconditionally by default, so escape codes reached a
/// pipe, a CI log and a `--color never` run. Logs follow the same rule as the
/// report: `--color` decides, and under `auto` only a terminal without
/// `NO_COLOR` is styled.
fn log_ansi(choice: ColorChoice, stderr_is_terminal: bool, no_color: bool) -> bool {
    match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => stderr_is_terminal && !no_color,
    }
}

/// Output rendering format.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    /// Colored, human-oriented output.
    Pretty,
    /// JSON.
    Json,
    /// TOON (Token-Oriented Object Notation).
    Toon,
    /// SARIF 2.1.0, for `poly lint` only.
    Sarif,
}

impl OutputFormat {
    /// The error for a command that does not write SARIF, or `Ok` for any other format.
    ///
    /// `OutputFormat` is shared by every command with a `--format` flag, but a SARIF log describes
    /// lint findings only; the other commands call this before they render.
    ///
    /// # Errors
    ///
    /// When the format is [`OutputFormat::Sarif`].
    pub fn reject_sarif(self, command: &str) -> anyhow::Result<()> {
        match self {
            Self::Sarif => anyhow::bail!(
                "`--format sarif` is only supported by `poly lint`, not `poly {command}`; use pretty, json or toon"
            ),
            Self::Pretty | Self::Json | Self::Toon => Ok(()),
        }
    }
}

/// Flags shared by `lint` and `fmt`.
#[derive(Args)]
pub struct CommonArgs {
    /// Files or directories to process (default: current directory).
    pub paths: Vec<PathBuf>,

    /// Only process the files changed since this revision: those changed between
    /// `merge-base(REV, --to)` and `--to` (default `HEAD`), kept only where normal
    /// discovery would reach them (excludes, generated files and per-file ignores apply).
    ///
    /// Committed changes only: staged, unstaged and untracked edits are not in the range.
    /// A renamed file counts as its new path and a deleted file is not processed. A range
    /// that changed nothing exits 0 with a note. Outside a git repository, with a revision
    /// that does not resolve, or in a shallow clone missing the revision or a merge base,
    /// the run exits 2 instead of processing everything. The run is path-scoped, so the
    /// whole-project phase is skipped unless `--workspace always` is given.
    #[arg(long, value_name = "REV", conflicts_with = "paths")]
    pub changed_since: Option<String>,

    /// End of the `--changed-since` range (default `HEAD`).
    #[arg(long, value_name = "REV", requires = "changed_since")]
    pub to: Option<String>,

    /// Output format.
    #[arg(long, value_enum, default_value_t = OutputFormat::Pretty)]
    pub format: OutputFormat,

    /// Disable the result cache.
    #[arg(long)]
    pub no_cache: bool,

    /// Number of parallel jobs (default: all logical cores).
    #[arg(short = 'j', long)]
    pub jobs: Option<usize>,

    /// Gitignore-style glob to exclude from discovery (repeatable). Merged with
    /// the config's `[discovery] exclude`. Example: `--exclude 'test_apps/**'`.
    ///
    /// Matching is gitignore-style, which means a pattern that does not start
    /// with `/` matches a directory of that name **at any depth**, not only at
    /// the root: `--exclude 'e2e/**'` prunes the top-level `e2e/` and also
    /// `src/test/java/io/xberg/e2e/`, where `e2e` is just a package name. Anchor
    /// the pattern with a leading slash to mean only the top-level directory:
    /// `--exclude '/e2e/**'`. Run `poly doctor` to see which rules are matching
    /// at more than one depth.
    #[arg(long = "exclude", value_name = "GLOB")]
    pub exclude: Vec<String>,

    /// Apply fixes in place: autofixes for `lint`, formatting for `fmt`. The
    /// default is a dry run that reports what would change and writes nothing.
    #[arg(long)]
    pub fix: bool,

    /// Check explicitly named files or directory roots even when they match the
    /// exclude set.
    ///
    /// This is an explicit safety override for one-off inspection, and it beats
    /// `[discovery] force_exclude`. Exclusions below an included directory remain
    /// active. To pin the opposite for one run, use
    /// `--set discovery.force_exclude=true`.
    #[arg(long)]
    pub include_excluded: bool,

    /// Rewrite hash-stamped generated files too.
    ///
    /// A `DO NOT EDIT` / `@generated` banner does **not** hold poly back: those
    /// files are linted, formatted and fixed like any other. What this flag
    /// overrides is narrower — a header that stamps a content hash over the file
    /// body (`<project>:hash:<digest>`). Reformatting one invalidates the hash,
    /// so the generator's verify step reports drift on a file nobody edited and
    /// the remedy is a regen that throws the change away. `poly fmt` skips those
    /// files and `poly lint --fix` reports on them without rewriting; this opts
    /// back in.
    ///
    /// Unrelated to `[discovery] generated`, which decides whether poly looks at
    /// generated files at all (`--set discovery.generated=false` skips them for
    /// one run).
    #[arg(long)]
    pub fix_generated: bool,

    /// Restrict the run to the named engines, by the tool id you configure them
    /// under (`ruff`, `typos`, `oxc`, …). Repeatable and comma-separated.
    ///
    /// Narrows and never widens: an engine your config leaves off stays off when
    /// you name it here, so this cannot switch a backend on. A name no engine
    /// answers to fails the run (exit 2) rather than quietly checking nothing.
    ///
    /// Engine ids are unique per language, not globally, so `--only biome`
    /// selects every engine answering to that name — the CSS one and the GraphQL
    /// one both.
    ///
    /// Naming any engine also skips the whole-project phase, which is made of
    /// tools rather than engines; `poly lint` prints a note saying so.
    #[arg(long, value_name = "ENGINE", value_delimiter = ',', conflicts_with = "skip")]
    pub only: Vec<String>,

    /// Drop the named engines from the run, keeping every other routed engine.
    /// The complement of `--only`, and subject to the same rules.
    #[arg(long, value_name = "ENGINE", value_delimiter = ',')]
    pub skip: Vec<String>,

    /// Fail the run (exit 2) if any file was skipped. Equivalent to
    /// `--max-skips 0`.
    ///
    /// A skipped file is one nothing inspected: a path named on the command line
    /// that no engine covers, or a file every routed backend declined. They are
    /// always reported; this makes them fatal for a gate that needs coverage to
    /// be total. The failure names every file it fired on.
    #[arg(long, conflicts_with = "max_skips")]
    pub deny_skips: bool,

    /// Fail the run (exit 2) if more than N files were skipped.
    ///
    /// The budgeted form of `--deny-skips`, for a repo with a known, bounded set
    /// of files poly cannot check: the gate holds the number steady instead of
    /// letting it grow unnoticed.
    #[arg(long, value_name = "N")]
    pub max_skips: Option<usize>,

    /// After the report, print per-phase wall time and a per-engine table (calls,
    /// wall, own and child-process CPU, p95, slowest file) to stderr. Also enabled
    /// by `POLY_TIMINGS=1`.
    ///
    /// Collection does not change what the run does, so the stat-replay fast path
    /// stays on, unlike `--debug`.
    #[arg(long)]
    pub timings: bool,

    /// Override a config key for this run (repeatable), as a TOML layer above
    /// `poly.local.toml`. `KEY` is a dotted TOML path, `VALUE` a TOML value; a
    /// value that is not valid TOML is taken as a string.
    ///
    /// Replaces the old per-option flags: `--set discovery.force_exclude=true`
    /// (was `--force-exclude`), `--set discovery.generated=true` (was
    /// `--include-generated`) and `--set discovery.generated=false` (was
    /// `--skip-generated`).
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub set: Vec<String>,

    /// What to do when a file needs an engine component that is not installed.
    /// Overrides `[components] on_missing`.
    ///
    /// `fail` (the default) exits 2 when a needed component is not installed; `skip`
    /// skips the files it would have handled and charges them to the skip budget.
    #[arg(long, value_enum, value_name = "ACTION")]
    pub on_missing: Option<OnMissing>,
}

/// Exit code for a run that could not verify what it was asked to.
///
/// Shared with the missing-path and unparseable-file paths: 0 is clean, 1 is
/// findings (or drift), and 2 is "this run did not check what you asked" —
/// callers legitimately treat 1 as success for `--fix`, so a coverage failure
/// must never land there.
const EXIT_NOT_VERIFIED: u8 = 2;

/// Print a machine-readable document to stdout, or turn a render failure into
/// the not-verified exit code. Returns that code on failure, for the caller to
/// propagate.
///
/// Nothing is printed on failure, deliberately. The renderers used to fall back
/// to `[]`, which is byte-identical to a clean run over zero findings — and
/// since the exit code is derived from the run rather than from the render, a
/// warning-only run whose report failed to serialize exited `0` with an empty
/// document. A gate reading either signal would have called that success.
fn emit_structured(rendered: Result<String, report::RenderError>) -> Result<(), u8> {
    match rendered {
        Ok(document) => {
            println!("{document}");
            Ok(())
        }
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("error: no machine-readable report was written; this run verified nothing");
            Err(EXIT_NOT_VERIFIED)
        }
    }
}

/// When `poly lint` runs the whole-project phase (`--workspace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum WorkspaceMode {
    /// Run it for a whole-repository run, skip it for a path-scoped one, and
    /// follow `[workspace] run`.
    #[default]
    Auto,
    /// Run it even though explicit paths were given.
    Always,
    /// Skip it: only the per-file tier runs.
    Never,
}

/// `poly lint` arguments.
#[derive(Args)]
pub struct LintArgs {
    /// Whether to run the whole-project phase (`cargo clippy` and the other
    /// configured whole-workspace tools).
    ///
    /// `auto` runs it for a whole-repository `poly lint` (what a `pre-commit`
    /// hook would run) and skips it when explicit paths narrow the run, because
    /// naming a file should not escalate to an unbounded whole-workspace `cargo`
    /// build. `always` opts back in for a path-scoped run — a commit gate that
    /// lints staged paths and wants clippy should say so — and the phase is
    /// still never path-scoped: the tools cover the whole repository regardless
    /// of the named paths and of `[discovery] exclude`. `never` checks only the
    /// per-file tier.
    ///
    /// `never` is also what makes a run read-only. Without `--fix` poly applies
    /// no fixes, but the whole-project phase still *executes* those tools
    /// against the live worktree, and their own side effects (a refreshed lock
    /// file, a populated build or type-checker cache) are not poly's to control.
    #[arg(long, value_enum, default_value_t = WorkspaceMode::Auto, value_name = "WHEN")]
    pub workspace: WorkspaceMode,

    /// The lowest severity that fails the run (exit 1): any finding at or above it does.
    ///
    /// `error` (the default) is the long-standing gate: warnings and info are reported and
    /// never fail the run. `warning` also fails on warnings, `info` also on info. A run that
    /// did not verify (exit 2) keeps priority over any gate.
    #[arg(long, value_enum, default_value_t = FailOn::Error, value_name = "SEVERITY")]
    pub fail_on: FailOn,

    /// Fail the run (exit 1) if more than N warning-severity findings remain.
    ///
    /// Independent of `--fail-on` and combinable with it: `--max-warnings 10` alone lets a
    /// codebase hold ten warnings while keeping the count from growing.
    #[arg(long, value_name = "N")]
    pub max_warnings: Option<usize>,

    /// With `--fix`, also apply fixes the engine marks unsafe: they can change what the code does, so
    /// review the result.
    ///
    /// Without it `--fix` applies safe fixes, and also any unsafe fix an engine enables through its own
    /// `unsafe_fixes` option. With it, the flag also applies unsafe fixes for this run, overriding that
    /// option; without it the option keeps its meaning. A fix an engine only suggests is never applied.
    /// A finding offers alternative fixes: at most one is applied.
    #[arg(long, requires = "fix")]
    pub unsafe_fixes: bool,

    /// Flags shared with `poly fmt`.
    #[command(flatten)]
    pub common: CommonArgs,
}

impl LintArgs {
    /// The severity gate these flags set.
    #[must_use]
    pub fn gate(&self) -> Gate {
        Gate {
            fail_on: self.fail_on.into(),
            max_warnings: self.max_warnings,
        }
    }
}

/// The severities `--fail-on` accepts, from the one that gates least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum FailOn {
    /// Error-severity findings only.
    Error,
    /// Errors and warnings.
    Warning,
    /// Errors, warnings and info.
    Info,
}

impl From<FailOn> for Severity {
    fn from(value: FailOn) -> Self {
        match value {
            FailOn::Error => Self::Error,
            FailOn::Warning => Self::Warning,
            FailOn::Info => Self::Info,
        }
    }
}

/// `poly fmt` arguments.
#[derive(Args)]
pub struct FmtArgs {
    /// Removed: the dry run is already the default. Kept hidden for one major
    /// version so the failure carries a hint instead of an unknown-flag error.
    #[arg(long, hide = true)]
    pub check: bool,

    /// With `--fix`, exit 1 when files were reformatted instead of 0. For a CI
    /// step that must fail when the committed tree was not already formatted.
    /// Files the formatter could not process exit 2 either way.
    #[arg(long, requires = "fix")]
    pub exit_nonzero_on_fix: bool,

    /// Flags shared with `poly lint`.
    #[command(flatten)]
    pub common: CommonArgs,
}

/// Run the lint pipeline and map the outcome to a process exit code.
pub fn run_lint(args: LintArgs) -> ExitCode {
    let no_workspace = args.workspace == WorkspaceMode::Never;
    let force_workspace = args.workspace == WorkspaceMode::Always;
    let gate = args.gate();
    let unsafe_fixes = args.unsafe_fixes;
    let common = args.common;
    let flags = global();
    init_logging_at(flags.debug, flags.quiet);
    apply_color();
    let verbosity = Verbosity::from_flags(flags.quiet, flags.verbose, flags.debug);
    timings::start(&common);
    let phase = poly_core::timings::phase("config load");
    let prepared = prepare_with_poly(&common);
    drop(phase);
    let (paths, config, mut opts, poly_config) = match prepared {
        Ok(triple) => triple,
        Err(code) => return code,
    };
    opts.unsafe_fixes = unsafe_fixes;

    // Explicit paths scope the run. Without this, `poly lint some/file.py` looks
    // like a sub-second operation but escalates to an unbounded whole-workspace
    // cargo build — which, when another process holds the cargo package lock,
    // blocks indefinitely with nothing in the argument list to suggest why.
    //
    // But `poly lint .` is how people say "lint everything", so naming the root
    // is a request for the whole project, not a narrowing of it. Treating it as
    // path-scoped meant a repo whose CI ran `poly lint .` quietly got the weaker
    // check for several sessions and reported itself clean on that basis —
    // silent under-checking, the expensive failure direction.
    let narrowed_to_paths =
        common.changed_since.is_some() || (!common.paths.is_empty() && !any_path_is_workspace_root(&common.paths));
    let path_scoped = narrowed_to_paths && !force_workspace;
    // Loaded *before* the per-file run, not after it: the per-file tier decides
    // there and then whether a file's language went unlinted, and a run that is
    // about to lint every `.rs` file with clippy must not first record them as
    // `no lint rules for Rust`. The same value drives the phase itself below, so
    // the coverage predicted here and the tools that run are read from one
    // config. `None` means the phase does not run at all; a load failure is
    // carried rather than raised, so the findings the per-file tier did produce
    // are still reported before the run fails on it.
    // Naming engines scopes the run to the per-file tier. The whole-project
    // phase is made of tools (`cargo clippy`, `cargo-deny`), not engines, so
    // there is nothing there for `--only ruff` to select — and running it anyway
    // is exactly the cost the flag exists to avoid.
    //
    // The bypass has to reach `externally_linted_languages` too, and does so by
    // construction: that value is derived from `workspace_config` below. Were
    // the phase merely skipped later, the per-file tier would still have been
    // told Rust was linted elsewhere and would have suppressed the skip for
    // every `.rs` file nothing looked at.
    let engines_selected = !common.only.is_empty() || !common.skip.is_empty();
    let workspace_config = (!no_workspace && !path_scoped && !engines_selected).then_some(&poly_config);
    // Planned once: the languages declared to the per-file tier below and the
    // tools the phase runs come from the same lowering.
    let workspace_plan = workspace_config.map(poly_workspace::plan_workspace_lint);
    opts.externally_linted_languages = match &workspace_plan {
        Some(plan) => workspace_coverage::workspace_lint_languages(plan),
        None => Vec::new(),
    };

    let pretty = matches!(common.format, OutputFormat::Pretty);
    // The whole-project tools are child processes and share nothing with the
    // per-file tier, so under a read-only run they overlap with it. Under
    // `--fix` both tiers write to the tree, so they stay sequential.
    let overlap_phase = workspace_plan.is_some() && !common.fix;
    let phase_options = poly_workspace::WorkspaceLintOptions {
        fix: common.fix,
        jobs: common.jobs,
        no_cache: common.no_cache,
        report_to_stdout: pretty,
    };

    // A run over a large repository prints nothing for ten seconds or more,
    // which reads as a hang. The indicator is transient, stderr-only, and never
    // reaches the worker threads — see `progress`.
    let mut phase_error: Option<String> = None;
    let mut workspace_plan = workspace_plan;
    let (run, mut overlapped_phase) = workspace_phase::overlapped(
        workspace_config.filter(|_| overlap_phase),
        &mut workspace_plan,
        &phase_options,
        animations_enabled(&common),
        || {
            let spinner = progress::Progress::start("linting", animations_enabled(&common));
            let run = poly_core::lint_run(&paths, &config, &opts, common.fix, flags.debug);
            spinner.finish();
            run
        },
    );
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };
    let results = &run.results;
    let mut sarif_deferred = false;

    // A structured document must hold the phase's result, so the phase finishes
    // before the document is written; the human report keeps its order (per-file
    // report first, phase block after).
    let mut executed = match (pretty, workspace_config) {
        (false, Some(config)) => {
            let phase = poly_core::timings::phase("whole-project phase");
            let outcome = workspace_phase::execute(
                config,
                workspace_plan.take(),
                overlapped_phase.take(),
                &phase_options,
                animations_enabled(&common),
            );
            drop(phase);
            Some(outcome)
        }
        _ => None,
    };
    let document = || {
        let report = executed
            .as_ref()
            .and_then(|outcome| outcome.as_ref().ok())
            .and_then(|outcome| outcome.document_report(common.fix));
        poly_core::report::LintDocument::from_run_with_budget(&run, run_request(&common).max_skips)
            .with_whole_project(report)
    };

    let _ = match common.format {
        OutputFormat::Pretty => report::report_lint_pretty_run(&run, verbosity),
        OutputFormat::Json => {
            if let Err(code) = emit_structured(report::render_json(&document())) {
                return ExitCode::from(code);
            }
            report::eprint_discovery_note(&run.discovery, verbosity);
            report::eprint_skip_note(&run.skipped, verbosity);
            report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Lint);
            report::eprint_lint_errors(&run.errors);
            results.iter().map(|r| r.diagnostics.len()).sum()
        }
        OutputFormat::Toon => {
            if let Err(code) = emit_structured(report::render_toon(&document())) {
                return ExitCode::from(code);
            }
            report::eprint_discovery_note(&run.discovery, verbosity);
            report::eprint_skip_note(&run.skipped, verbosity);
            report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Lint);
            report::eprint_lint_errors(&run.errors);
            results.iter().map(|r| r.diagnostics.len()).sum()
        }
        OutputFormat::Sarif => {
            // Deferred until the whole-project phase has run: its failure belongs in the
            // invocation, and on `--fix` the phase runs after the per-file tier reports.
            sarif_deferred = true;
            results.iter().map(|r| r.diagnostics.len()).sum()
        }
    };

    // Reported here, folded into the exit code at the end: a strictness flag
    // must change the verdict, not what else the run does.
    report_skip_budget(&common, &run.skipped);
    report_blocking_components(&run.components);
    trust_cmd::eprint_untrusted_note();

    let workspace_ok = match workspace_config {
        // Only explain the skip when path scoping caused it. `--workspace never`
        // is an explicit opt-out and needs no narration.
        None => {
            if engines_selected && !no_workspace && pretty {
                eprintln!(
                    "note: whole-project phase skipped because --only/--skip names engines, and that phase runs tools"
                );
            } else if path_scoped && !no_workspace && pretty {
                eprintln!(
                    "note: whole-project phase skipped for path-scoped run (pass --workspace always to include it)"
                );
            }
            true
        }
        Some(config) => {
            // The mirror of the skip note above: `--workspace always` reverses the
            // scoping the paths asked for, and the phase then covers the whole
            // repository — a whole-project tool has no file list to narrow (the
            // phase passes none) and `[discovery] exclude` filters poly's own
            // discovery, not what such a tool reads. Silence about that read as a
            // dropped filter to a consumer who saw findings from outside the paths
            // they named. Printed to stderr in every format, like the other notes,
            // so a `--format json` consumer sees it too.
            if narrowed_to_paths {
                eprintln!(
                    "note: whole-project phase covers the entire repository, not just the named paths \
                     (and not filtered by [discovery] exclude)"
                );
            }
            let outcome = executed.take().unwrap_or_else(|| {
                let phase = poly_core::timings::phase("whole-project phase");
                let outcome = workspace_phase::execute(
                    config,
                    workspace_plan.take(),
                    overlapped_phase.take(),
                    &phase_options,
                    animations_enabled(&common),
                );
                drop(phase);
                outcome
            });
            match outcome.map(|outcome| workspace_phase::render(&outcome, &phase_options)) {
                Ok(ok) => ok,
                Err(e) => {
                    eprintln!("error: whole-project lint phase failed: {e:#}");
                    phase_error = Some(format!("{e:#}"));
                    false
                }
            }
        }
    };

    if sarif_deferred {
        let root = match std::env::current_dir() {
            Ok(root) => root,
            Err(error) => {
                eprintln!("error: cannot resolve the working directory for SARIF paths: {error}");
                return ExitCode::from(EXIT_NOT_VERIFIED);
            }
        };
        let context = report::SarifContext {
            tool_version: env!("CARGO_PKG_VERSION"),
            root: &root,
            execution_successful: !matches!(
                Verdict::of_lint(&run, run_request(&common).max_skips, &gate),
                Verdict::NotVerified(_)
            ),
            phase_error: phase_error.as_deref(),
        };
        if let Err(code) = emit_structured(report::report_lint_sarif_run(&run, &context)) {
            return ExitCode::from(code);
        }
        report::eprint_discovery_note(&run.discovery, verbosity);
        report::eprint_skip_note(&run.skipped, verbosity);
        report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Lint);
        report::eprint_lint_errors(&run.errors);
    }
    if phase_error.is_some() {
        return ExitCode::from(2);
    }

    timings::print(&common);

    // A file whose engine failed was not checked, so it belongs with the other
    // coverage failures in 2 — never in 1, which callers treat as "findings to
    // fix" and, under `--fix`, as success. The findings that *were* produced are
    // still reported above; only the verdict changes.
    let verdict = Verdict::of_lint(&run, run_request(&common).max_skips, &gate);
    report_gate(&gate, &run, &verdict);
    match verdict {
        Verdict::Clean if workspace_ok => ExitCode::SUCCESS,
        // A failing whole-project tool is a finding, like an error-severity diagnostic.
        Verdict::Clean | Verdict::Findings => ExitCode::from(1),
        Verdict::NotVerified(_) => ExitCode::from(EXIT_NOT_VERIFIED),
    }
}

/// Name what crossed a widened `--fail-on` / `--max-warnings` gate, on stderr so it survives
/// `--format json` piping. Said only for a run that verified: exit 2 outranks the gate.
fn report_gate(gate: &Gate, run: &poly_core::LintRun, verdict: &Verdict) {
    if *verdict != Verdict::Findings {
        return;
    }
    let severities = run
        .results
        .iter()
        .flat_map(|result| result.diagnostics.iter().map(|d| d.severity));
    for reason in gate.widened_reasons(severities) {
        eprintln!("error: {reason}");
    }
}

/// Apply `--deny-skips` / `--max-skips`, naming every file that put the run over
/// budget. Returns whether the caller must fail the run.
///
/// The names are the point. A gate that fails with "3 files were skipped" and no
/// paths reproduces the defect the flag exists to fix, one level up: the
/// consumer is again left reconstructing which files poly meant. Printed to
/// stderr so it survives `--format json` piping.
fn report_skip_budget(common: &CommonArgs, skipped: &[poly_core::SkippedFile]) -> bool {
    let budget = run_request(common).max_skips;
    // Files left unchecked by an instruction the caller wrote are not charged; see `over_budget`.
    let charged = over_budget(skipped, budget);
    if charged.is_empty() {
        return false;
    }
    for entry in &charged {
        eprintln!("error: skipped {}: {}", entry.path.display(), entry.reason);
    }
    eprintln!(
        "error: refusing to report success for {} skipped (limit {})",
        report::files(charged.len()),
        budget.unwrap_or_default()
    );
    true
}

/// Whether this run may draw a progress indicator.
///
/// A user who turned colour off asked for plain output, and animation is
/// decoration by the same argument; `NO_COLOR` says the same thing from the
/// environment. Everything else — a pipe, a file, a CI log — is ruled out by
/// [`progress::Progress::start`] itself, which draws only to a terminal.
fn animations_enabled(_common: &CommonArgs) -> bool {
    global().color != ColorChoice::Never && std::env::var_os("NO_COLOR").is_none()
}

/// Run the format pipeline and map the outcome to a process exit code.
pub fn run_fmt(args: FmtArgs) -> ExitCode {
    if args.check {
        eprintln!("error: `poly fmt --check` was removed: the dry run is the default, so drop --check");
        return ExitCode::from(EXIT_NOT_VERIFIED);
    }
    let common = &args.common;
    if let Err(error) = common.format.reject_sarif("fmt") {
        eprintln!("error: {error}");
        return ExitCode::from(2);
    }
    let flags = global();
    init_logging_at(flags.debug, flags.quiet);
    apply_color();
    let verbosity = Verbosity::from_flags(flags.quiet, flags.verbose, flags.debug);
    timings::start(common);
    let phase = poly_core::timings::phase("config load");
    let prepared = prepare(common);
    drop(phase);
    let (paths, config, opts) = match prepared {
        Ok(triple) => triple,
        Err(code) => return code,
    };

    let write = common.fix;
    let spinner = progress::Progress::start("formatting", animations_enabled(common));
    let formatted = poly_core::format_run(&paths, &config, &opts, write, flags.debug);
    spinner.finish();
    let verdict = match formatted {
        Ok(run) => {
            report_blocking_components(&run.components);
            let _ = match common.format {
                OutputFormat::Sarif => unreachable!("rejected before the run"),
                OutputFormat::Pretty => report::report_format_pretty_run(&run, !write, verbosity),
                OutputFormat::Json => {
                    if let Err(code) = emit_structured(report::render_json(
                        &report::FormatDocument::from_run_with_budget(&run, run_request(common).max_skips),
                    )) {
                        return ExitCode::from(code);
                    }
                    report::eprint_discovery_note(&run.discovery, verbosity);
                    report::eprint_skip_note(&run.skipped, verbosity);
                    report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Format);
                    report::eprint_format_errors(&run.errors);
                    run.results.iter().filter(|r| r.changed).count()
                }
                OutputFormat::Toon => {
                    if let Err(code) = emit_structured(report::render_toon(
                        &report::FormatDocument::from_run_with_budget(&run, run_request(common).max_skips),
                    )) {
                        return ExitCode::from(code);
                    }
                    report::eprint_discovery_note(&run.discovery, verbosity);
                    report::eprint_skip_note(&run.skipped, verbosity);
                    report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Format);
                    report::eprint_format_errors(&run.errors);
                    run.results.iter().filter(|r| r.changed).count()
                }
            };
            trust_cmd::eprint_untrusted_note();
            report_skip_budget(common, &run.skipped);
            Verdict::of_format(&run, run_request(common).max_skips)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };

    timings::print(common);

    // `poly fmt` is a pure formatter: it runs only the per-file formatting tier
    // above and never the whole-project lint phase (`cargo clippy`/`-sort`/
    // `-machete`/`-deny`). Those are linting, not formatting — they belong to
    // `poly lint` (and the commit gate), never to `fmt`.
    //
    // Exit codes are a contract consumers automate against: 0 = clean, or fixed
    // under `--fix` (1 with `--exit-nonzero-on-fix`), 1 = files would change
    // (dry run), 2 = the run failed. A file the engine
    // could not parse belongs in 2, never in 0 — it was not verified — and
    // never in 1, which callers legitimately treat as success for `--fix`.
    // A skip budget breach lands in 2 for the same reason a parse failure does:
    // those files were not verified, and 1 is a code callers treat as success.
    match verdict {
        Verdict::NotVerified(_) => ExitCode::from(EXIT_NOT_VERIFIED),
        // Drift a `--fix` run rewrote is success unless the caller asked otherwise.
        Verdict::Findings if !(write && !args.exit_nonzero_on_fix) => ExitCode::from(1),
        Verdict::Clean | Verdict::Findings => ExitCode::SUCCESS,
    }
}

/// Map `--color` onto owo-colors' process-wide override. `auto` installs none,
/// leaving TTY detection and `NO_COLOR` to `if_supports_color`.
fn apply_color() {
    match global().color {
        ColorChoice::Never => owo_colors::set_override(false),
        ColorChoice::Always => owo_colors::set_override(true),
        ColorChoice::Auto => {}
    }
}

/// The shared [`RunRequest`] these flags stand for. `poly_host_services::run::run_options`
/// turns it into the run options, the same way it does for an MCP `check` or `fix` call, so a
/// flag behaves identically on both surfaces (`tests/mcp_flag_coverage.rs` fails on a flag
/// that is neither mapped here nor excluded with a reason).
fn run_request(common: &CommonArgs) -> RunRequest {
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
        unsafe_fixes: false,
        debug: global().debug,
    }
}

/// Resolve paths, load config, and build run options; on config failure return
/// the exit code to propagate.
fn prepare(common: &CommonArgs) -> Result<(Vec<PathBuf>, Config, RunOptions), ExitCode> {
    prepare_with_poly(common).map(|(paths, config, opts, _)| (paths, config, opts))
}

/// [`prepare`], also handing back the parsed [`poly_config::PolyConfig`] so a
/// caller that needs the `[hooks]`/`[workspace]` sections does not parse the
/// same file again.
fn prepare_with_poly(
    common: &CommonArgs,
) -> Result<(Vec<PathBuf>, Config, RunOptions, poly_config::PolyConfig), ExitCode> {
    // `--changed-since` narrows a run to the paths a revision range touched; a named path list
    // still wins over it, which is what the caller typed.
    let named = match changed_since::selected_paths(common)? {
        Some(changed) if common.paths.is_empty() => changed,
        _ => common.paths.clone(),
    };
    let (paths, config, mut opts, poly_config) = prepare_request(&named, &common.set, run_request(common))?;
    // `--set discovery.generated=…` reaches every config through `poly_config`, so `generated`
    // stays unset here; `externally_linted_languages` is filled in by `run_lint` once it knows
    // whether the whole-project phase runs.
    opts.timings = timings::requested(common);
    Ok((paths, config, opts, poly_config))
}

/// The paths a run covers (the current directory when none are named), the loaded config and the
/// run options `request` stands for, with the `--set` overrides in `sets` installed. On a missing
/// path, a bad override or a config failure, the exit code to propagate.
fn prepare_request(
    named: &[PathBuf],
    sets: &[String],
    request: RunRequest,
) -> Result<(Vec<PathBuf>, Config, RunOptions, poly_config::PolyConfig), ExitCode> {
    let paths = if named.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        named.to_vec()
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
fn any_path_is_workspace_root(paths: &[PathBuf]) -> bool {
    let Ok(cwd) = std::env::current_dir().and_then(|p| p.canonicalize()) else {
        return false;
    };
    paths
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .any(|path| path == cwd)
}

fn load_poly_config(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component_notes::component_lines;
    use poly_core::components::{ComponentsReport, MissingComponent};
    use poly_core::{Diagnostic, LintResult, Severity};

    #[test]
    fn log_lines_are_styled_only_where_the_report_would_be() {
        assert!(log_ansi(ColorChoice::Auto, true, false));
        assert!(
            !log_ansi(ColorChoice::Auto, false, false),
            "a pipe gets no escape codes"
        );
        assert!(!log_ansi(ColorChoice::Auto, true, true), "NO_COLOR wins under auto");
        assert!(!log_ansi(ColorChoice::Never, true, false));
        assert!(log_ansi(ColorChoice::Always, false, true));
    }

    #[test]
    fn a_skipped_component_is_a_warning_and_a_blocking_one_an_error() {
        let missing = |name: &str, blocking| MissingComponent {
            name: name.into(),
            kind: "offline".into(),
            reason: format!("component not installed: {name} (offline)"),
            blocking,
        };
        let report = ComponentsReport {
            missing: vec![missing("python", false), missing("web", true)],
            ..ComponentsReport::default()
        };
        let lines = component_lines(&report);
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("warning: component not installed: python (offline)"),
            "{lines:?}"
        );
        assert!(lines[0].contains("skipped, not checked"), "{lines:?}");
        assert_eq!(lines[1], "error: component not installed: web (offline)");
        assert!(report_blocking_components(&report));
        let only_skipped = ComponentsReport {
            missing: vec![missing("python", false)],
            ..ComponentsReport::default()
        };
        assert!(!report_blocking_components(&only_skipped));
    }

    fn diag(severity: Severity) -> Diagnostic {
        Diagnostic::new("test", severity, "test finding")
    }

    fn result(diagnostics: Vec<Diagnostic>) -> LintResult {
        LintResult {
            suppressed: Vec::new(),
            path: PathBuf::from("test.rs"),
            config: 0,
            diagnostics,
            fix_withheld_generated: false,
            fixed: 0,
            skipped: None,
            error: None,
            debug: None,
        }
    }

    /// A `LintResult` whose path is valid to the OS but cannot be encoded as
    /// JSON — the real trigger for a render failure, since a Linux checkout may
    /// legally hold a non-UTF-8 filename and poly's discovery walks it.
    #[cfg(unix)]
    fn unrenderable_result() -> LintResult {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        LintResult {
            suppressed: Vec::new(),
            path: PathBuf::from(OsString::from_vec(vec![b'b', b'a', b'd', 0xff, b'.', b'p', b'y'])),
            config: 0,
            diagnostics: vec![diag(Severity::Warning)],
            fix_withheld_generated: false,
            fixed: 0,
            skipped: None,
            error: None,
            debug: None,
        }
    }

    /// The false-pass this guards: the renderer used to swallow the failure and
    /// return `[]`, and the exit code is computed from the run rather than the
    /// render — so a warning-only run exited `0` with an empty document, which is
    /// byte-identical to a clean run. The exit code must now say the run failed.
    #[cfg(unix)]
    #[test]
    fn structured_render_failure_yields_the_not_verified_exit_code() {
        let results = vec![unrenderable_result()];

        let rendered = report::report_lint_json(&results);
        assert!(rendered.is_err(), "a non-UTF-8 path must fail to render as JSON");
        assert_eq!(
            emit_structured(rendered),
            Err(EXIT_NOT_VERIFIED),
            "a failed render must not report success"
        );
    }

    #[cfg(unix)]
    #[test]
    fn structured_toon_render_failure_yields_the_not_verified_exit_code() {
        let rendered = report::report_lint_toon(&[unrenderable_result()]);
        assert!(rendered.is_err(), "a non-UTF-8 path must fail to render as TOON");
        assert_eq!(emit_structured(rendered), Err(EXIT_NOT_VERIFIED));
    }

    #[test]
    fn a_rendered_document_is_emitted_and_reports_success() {
        let rendered = report::report_lint_json(&[result(vec![diag(Severity::Warning)])]);
        assert_eq!(emit_structured(rendered), Ok(()));
    }
}
