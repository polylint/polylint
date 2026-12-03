//! `poly metrics`: the per-symbol metrics document (ADR 0093).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, ValueEnum};
use poly_core::report::{self, MetricsDocument};
use poly_frontend_api::wire::{InstallMode, RunRequest};

use crate::{EXIT_NOT_VERIFIED, apply_color, global, init_logging_at, prepare_request};

/// How `poly metrics` prints the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum MetricsFormat {
    /// JSON.
    #[default]
    Json,
    /// TOON (Token-Oriented Object Notation).
    Toon,
}

/// `poly metrics` arguments.
#[derive(Args)]
pub struct MetricsArgs {
    /// Files or directories to measure (default: current directory).
    pub paths: Vec<PathBuf>,

    /// Output format.
    #[arg(long, value_enum, default_value_t = MetricsFormat::Json)]
    pub format: MetricsFormat,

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

    /// Measure explicitly named files or directory roots even when they match the exclude set.
    #[arg(long)]
    pub include_excluded: bool,
}

/// Measure every function and type under the paths and print the document, whatever the lint
/// thresholds are. Exits 0 when the document was written, 2 when it could not be.
pub fn run_metrics(args: MetricsArgs) -> ExitCode {
    let flags = global();
    init_logging_at(flags.debug, flags.quiet);
    apply_color();
    let request = RunRequest {
        paths: Vec::new(),
        exclude: args.exclude,
        config: flags.config.as_ref().map(|path| path.display().to_string()),
        include_excluded: args.include_excluded,
        only: Vec::new(),
        skip: Vec::new(),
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
            Err(code) => return code,
        };
    let run = match poly_core::metrics_run(&paths, &config, &opts) {
        Ok(run) => run,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::from(2);
        }
    };
    let document = MetricsDocument::from(run);
    let rendered = match args.format {
        MetricsFormat::Json => report::render_json(&document),
        MetricsFormat::Toon => report::render_toon(&document),
    };
    match rendered {
        Ok(text) => println!("{text}"),
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("error: no machine-readable report was written; this run verified nothing");
            return ExitCode::from(EXIT_NOT_VERIFIED);
        }
    }
    for error in &document.errors {
        eprintln!("error: {}: {}", error.path.display(), error.message);
    }
    if document.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_NOT_VERIFIED)
    }
}
