//! `poly baseline` — record the findings a tree already has, so a later gate can fail only on the
//! ones that appeared since (ADR 0108).
//!
//! `poly baseline write [PATHS]` runs the per-file lint tier (the same engines, config and
//! exclusions `poly lint` uses) and records every finding's fingerprint in a sorted, diff-friendly
//! JSON file. `poly lint --baseline <file>` then classifies each finding `new` or `existing` and
//! lists the recorded ones it no longer finds under `fixed_since_baseline`.
//!
//! The file is versioned and its schema is committed at `schemas/baseline.v1.schema.json`.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use poly_core::baseline::{BASELINE_FILE_NAME, Baseline, base_dir, scope_of};
use poly_frontend_api::wire::{InstallMode, RunRequest};

use crate::{EXIT_NOT_VERIFIED, apply_color, global, init_logging_at, prepare_request};

/// Which findings `--baseline-fail-on` counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum BaselineFailOn {
    /// Fail (exit 1) only on findings the baseline does not record.
    New,
    /// Fail on every finding, exactly as a run without a baseline does.
    #[default]
    All,
}

/// `poly baseline` arguments.
#[derive(Args)]
pub struct BaselineArgs {
    /// The operation to perform.
    #[command(subcommand)]
    pub command: BaselineCommand,
}

/// The `poly baseline` subcommands.
#[derive(Subcommand)]
pub enum BaselineCommand {
    /// Record the findings of the named paths as the baseline.
    Write(BaselineWriteArgs),
}

/// `poly baseline write` arguments.
#[derive(Args)]
pub struct BaselineWriteArgs {
    /// Files or directories to record (default: current directory).
    pub paths: Vec<PathBuf>,

    /// Where to write the baseline.
    #[arg(short = 'o', long, value_name = "FILE", default_value = BASELINE_FILE_NAME)]
    pub output: PathBuf,

    /// Refresh an existing baseline: replace its contents with what this run finds and report how
    /// many recorded entries no longer match (pruned).
    ///
    /// Required when the output file already exists, so a committed baseline is never replaced by
    /// accident.
    #[arg(long)]
    pub update: bool,

    /// Disable the result cache.
    #[arg(long)]
    pub no_cache: bool,

    /// Number of parallel jobs (default: all logical cores).
    #[arg(short = 'j', long)]
    pub jobs: Option<usize>,

    /// Gitignore-style glob to exclude from discovery (repeatable). Merged with the config's
    /// `[discovery] exclude`.
    #[arg(long = "exclude", value_name = "GLOB")]
    pub exclude: Vec<String>,

    /// Record explicitly named files or directory roots even when they match the exclude set.
    #[arg(long)]
    pub include_excluded: bool,

    /// Record only the named engines, by the tool id you configure them under. Narrows and never
    /// widens; a name no engine answers to fails the run.
    #[arg(long, value_name = "ENGINE", value_delimiter = ',', conflicts_with = "skip")]
    pub only: Vec<String>,

    /// Drop the named engines from the run. The complement of `--only`.
    #[arg(long, value_name = "ENGINE", value_delimiter = ',')]
    pub skip: Vec<String>,
}

/// A baseline a `--baseline` run is classified against: the file, the directory its paths are
/// relative to, and its contents.
pub struct LoadedBaseline {
    /// The file, as the caller named it.
    pub file: PathBuf,
    /// The absolute directory the file's paths are relative to.
    pub base: PathBuf,
    /// The recorded findings.
    pub baseline: Baseline,
}

/// Read a baseline and resolve its directory, or report the failure and return the exit code to
/// propagate — 2, because a run that cannot read its baseline verified nothing.
pub fn load_baseline(path: &std::path::Path) -> Result<LoadedBaseline, ExitCode> {
    let base = match base_dir(path) {
        Ok(base) => base,
        Err(error) => {
            eprintln!("error: {error:#}");
            return Err(ExitCode::from(EXIT_NOT_VERIFIED));
        }
    };
    match Baseline::read(path) {
        Ok(baseline) => Ok(LoadedBaseline {
            file: path.to_path_buf(),
            base,
            baseline,
        }),
        Err(error) => {
            eprintln!("error: {error:#}");
            Err(ExitCode::from(EXIT_NOT_VERIFIED))
        }
    }
}

/// Run `poly baseline`, mapping a failure to exit code 2.
pub fn run_baseline(args: BaselineArgs) -> ExitCode {
    match baseline(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("poly baseline: {error:#}");
            ExitCode::from(EXIT_NOT_VERIFIED)
        }
    }
}

fn baseline(args: BaselineArgs) -> Result<ExitCode> {
    match args.command {
        BaselineCommand::Write(write) => write_baseline(write),
    }
}

fn write_baseline(args: BaselineWriteArgs) -> Result<ExitCode> {
    let flags = global();
    init_logging_at(flags.debug, flags.quiet);
    apply_color();
    let request = RunRequest {
        paths: Vec::new(),
        exclude: args.exclude,
        config: flags.config.as_ref().map(|path| path.display().to_string()),
        include_excluded: args.include_excluded,
        only: args.only,
        skip: args.skip,
        max_skips: None,
        install: InstallMode::Config,
        on_missing: None,
        no_cache: args.no_cache,
        jobs: args.jobs,
        fix_generated: false,
        show_suppressed: false,
        unsafe_fixes: false,
        debug: flags.debug,
    };
    let (paths, config, opts, _) =
        match prepare_request((!args.paths.is_empty()).then_some(args.paths.as_slice()), &[], request) {
            Ok(prepared) => prepared,
            Err(code) => return Ok(code),
        };

    let base = base_dir(&args.output)?;
    let previous = match args.output.is_file() {
        true if args.update => Some(Baseline::read(&args.output)?),
        true => anyhow::bail!("{} already exists; pass --update to refresh it", args.output.display()),
        false => None,
    };

    let run = poly_core::lint_run(&paths, &config, &opts, false, flags.debug)
        .with_context(|| format!("recording the findings of {}", args.output.display()))?;
    check_coverage(&run)?;
    let baseline = Baseline::from_run(&run, &base, scope_of(&paths, &base));
    baseline.write(&args.output)?;

    let recorded = baseline.findings.len();
    match previous {
        Some(previous) => {
            let pruned = previous
                .findings
                .iter()
                .filter(|finding| {
                    !baseline
                        .findings
                        .iter()
                        .any(|recorded| recorded.fingerprint == finding.fingerprint)
                })
                .count();
            println!(
                "Updated {}: {} recorded; pruned {} that the run no longer finds.",
                args.output.display(),
                findings(recorded),
                findings(pruned)
            );
        }
        None => println!(
            "Recorded {} in {} (scope: {}).",
            findings(recorded),
            args.output.display(),
            baseline.scope.join(", ")
        ),
    }
    Ok(ExitCode::SUCCESS)
}

/// `count` and the plural noun, matching the report's typography.
fn findings(count: usize) -> String {
    poly_core::report::quantity(count, "finding", "findings")
}

/// Refuse a run that failed on files or needed a component it could not use, and say what it did
/// not look at.
///
/// A baseline recorded from a run that failed on files would silently omit their findings, so the
/// next `lint --baseline` would classify them as new — or worse, the run would look clean. A
/// blocking missing component is the same defect through a different door: with `on_missing =
/// "fail"` its files are reported as skipped, so the run carries no errors and an `--update` would
/// replace a baseline whose entries for those files were never re-checked. Intentional skips
/// (`on_missing = "skip"`) and ordinary findings are still recorded. Skipped and degraded coverage
/// is stated for the same reason a lint report states it: the file records what the run found, and
/// a baseline is only as good as the run behind it.
fn check_coverage(run: &poly_core::LintRun) -> Result<()> {
    if run.components.blocking() {
        for missing in run.components.missing.iter().filter(|missing| missing.blocking) {
            eprintln!("error: {}: {}", missing.name, missing.reason);
        }
        anyhow::bail!("refusing to record a baseline from a run that needed an unavailable component");
    }
    if !run.errors.is_empty() {
        for error in &run.errors {
            eprintln!("error: {}: {}", error.path.display(), error.message);
        }
        anyhow::bail!(
            "refusing to record a baseline from a run that failed on {}",
            findings(run.errors.len())
        );
    }
    poly_core::report::eprint_skip_note(&run.skipped, poly_core::Verbosity::Normal);
    poly_core::report::eprint_degraded_note(&run.degraded, poly_core::config::Kind::Lint);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use poly_core::LintError;
    use poly_core::components::{ComponentsReport, MissingComponent};
    use poly_core::discover::DiscoveryReport;

    fn run(components: ComponentsReport) -> poly_core::LintRun {
        poly_core::LintRun {
            results: Vec::new(),
            errors: Vec::new(),
            checked: 0,
            skipped: Vec::new(),
            suppressed: Vec::new(),
            degraded: Vec::new(),
            configs: Vec::new(),
            discovery: DiscoveryReport::default(),
            components,
            timings: None,
        }
    }

    fn missing(blocking: bool) -> MissingComponent {
        MissingComponent {
            name: "python".to_owned(),
            kind: "offline".to_owned(),
            reason: "component not installed: python (offline)".to_owned(),
            blocking,
        }
    }

    #[test]
    fn a_blocking_component_refuses_the_baseline_before_the_error_check() {
        let mut run = run(ComponentsReport {
            missing: vec![missing(true)],
            ..ComponentsReport::default()
        });
        run.errors.push(LintError::new("a.py", "unreadable"));

        let error = check_coverage(&run).expect_err("a blocking component must refuse the baseline");
        assert!(
            error.to_string().contains("unavailable component"),
            "the component check runs before the file-error check: {error}"
        );
    }

    #[test]
    fn a_component_skipped_on_purpose_does_not_refuse_the_baseline() {
        let run = run(ComponentsReport {
            missing: vec![missing(false)],
            ..ComponentsReport::default()
        });
        assert!(
            check_coverage(&run).is_ok(),
            "on_missing = \"skip\" is an instruction, not a failure"
        );
    }

    #[test]
    fn a_failed_file_still_refuses_the_baseline() {
        let mut run = run(ComponentsReport::default());
        run.errors.push(LintError::new("a.py", "unreadable"));

        let error = check_coverage(&run).expect_err("a failed file must refuse the baseline");
        assert!(error.to_string().contains("failed on 1 finding"), "{error}");
    }
}
