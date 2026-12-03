//! The per-symbol metrics run behind `poly metrics` (ADR 0093).
//!
//! It shares discovery, config resolution and the result cache with a lint run but runs no engine:
//! each file is measured by [`crate::engines::quality::measure`] and the measurement is cached per
//! file under the content, the language and the settings it depends on.

use std::path::PathBuf;

use anyhow::Context;
use std::sync::Arc;

use poly_cache::{Namespace, ResultCache};
use rayon::prelude::*;
use serde::Serialize;

use super::generated::acts_on_generated;
use super::skips::{BINARY_SKIP, GENERATED_SKIP, LOCKFILE_SKIP, SizeLimits, is_lock_file};
use super::{LintError, RunOptions, SkippedFile, build_config_set, configure_pool, open_cache};
use crate::config::{Config, Kind};
use crate::discover::{DiscoveredFile, discover_reporting};
use crate::engine::SourceFile;
use crate::engines::quality::{self, Measured, settings::Settings};
use crate::filter::{is_binary, is_generated_source};
use crate::resolve::ConfigSet;

/// Reason recorded when a file cannot be decoded, so nothing can be measured on it.
const INVALID_UTF8_SKIP: &str = "file is not valid UTF-8; metrics were skipped";

/// The cache entry id of a measurement, kept apart from the `quality` engine's lint findings.
const CACHE_ID: &str = "quality-metrics";

/// One analysed file: where it is, what language it is, and what it measures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileMetrics {
    /// The file, as discovery named it.
    pub path: PathBuf,
    /// The language id, as `[lint.<language>]` tables name it.
    pub language: String,
    /// Lines and symbols.
    #[serde(flatten)]
    pub measured: Measured,
}

/// What a metrics run produced: the analysed files, the ones it left out, and the ones it failed on.
#[derive(Debug, Clone, Default)]
pub struct MetricsRun {
    /// Analysed files, sorted by path.
    pub files: Vec<FileMetrics>,
    /// Files nothing was measured on, with the reason.
    pub skipped: Vec<SkippedFile>,
    /// Files that could not be read.
    pub errors: Vec<LintError>,
}

enum Outcome {
    Measured(FileMetrics),
    Skipped(SkippedFile),
    Failed(LintError),
}

/// Measure every discovered file under `paths`, serving unchanged files from the result cache.
///
/// # Errors
///
/// When the config set cannot be built or the cache cannot be opened.
pub fn metrics_run(paths: &[PathBuf], config: &Config, opts: &RunOptions) -> anyhow::Result<MetricsRun> {
    crate::engines::forget_run_memos();
    super::rooted::run(opts, paths, |paths| metrics_run_here(paths, config, opts))
}

/// [`metrics_run`] on the calling thread's root and pool.
fn metrics_run_here(paths: &[PathBuf], config: &Config, opts: &RunOptions) -> anyhow::Result<MetricsRun> {
    super::start_timings(opts);
    configure_pool(opts);
    let cache = open_cache(config, opts)?;
    let configs = build_config_set(paths, config, opts)?;
    let (files, discovery) = discover_reporting(paths, &configs, &opts.exclude, opts.force_exclude);
    // The same path named twice, or a file inside a named directory, is one file: measuring it
    // twice would put two records for one path in the document.
    let mut seen = rustc_hash::FxHashSet::default();
    let files: Vec<_> = files
        .into_iter()
        .filter(|file| seen.insert(file.path.clone()))
        .collect();
    let env = Env {
        cache: &cache,
        configs: &configs,
        limits: SizeLimits::of(&configs),
        act_on_generated: acts_on_generated(&configs, opts.generated),
        version: quality::measure_version(),
    };
    let outcomes: Vec<Outcome> = files.par_iter().map(|file| env.measure(file)).collect();
    let mut run = MetricsRun::default();
    // A directory the walk could not read leaves files unmeasured; that is a failed run, never a
    // complete document.
    for (path, message) in discovery.walk_errors {
        run.errors.push(LintError { path, message });
    }
    run.skipped.extend(super::skips::entryless_explicit_paths(
        paths,
        &files,
        &configs,
        &opts.exclude,
        opts.force_exclude,
    ));
    for outcome in outcomes {
        match outcome {
            Outcome::Measured(file) => run.files.push(file),
            Outcome::Skipped(skip) => run.skipped.push(skip),
            Outcome::Failed(error) => run.errors.push(error),
        }
    }
    run.files.sort_by(|a, b| a.path.cmp(&b.path));
    run.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    run.errors.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(run)
}

impl super::rooted::Relativize for MetricsRun {
    fn relativize(&mut self, prefix: &super::rooted::Prefix<'_>) {
        for file in &mut self.files {
            prefix.path(&mut file.path);
        }
        for skip in &mut self.skipped {
            prefix.path(&mut skip.path);
        }
        for error in &mut self.errors {
            prefix.path(&mut error.path);
            prefix.text(&mut error.message);
        }
    }
}

struct Env<'a> {
    cache: &'a Arc<dyn poly_cache::CacheStore>,
    configs: &'a ConfigSet,
    limits: SizeLimits,
    act_on_generated: Vec<bool>,
    version: String,
}

impl Env<'_> {
    fn measure(&self, file: &DiscoveredFile) -> Outcome {
        match self.try_measure(file) {
            Ok(Ok(measured)) => Outcome::Measured(FileMetrics {
                path: file.path.clone(),
                language: file.language.id().to_owned(),
                measured,
            }),
            Ok(Err(reason)) => Outcome::Skipped(SkippedFile {
                path: file.path.clone(),
                reason,
            }),
            Err(error) => Outcome::Failed(LintError {
                path: file.path.clone(),
                message: format!("{error:#}"),
            }),
        }
    }

    /// The measurement, or the reason the file is left out, or the failure to read it.
    fn try_measure(&self, file: &DiscoveredFile) -> anyhow::Result<Result<Measured, String>> {
        if is_lock_file(&file.path) {
            return Ok(Err(LOCKFILE_SKIP.to_owned()));
        }
        if let Some(reason) = self.limits.skip_reason(file.config_id, None, &file.path) {
            return Ok(Err(reason));
        }
        let bytes = std::fs::read(&file.path).with_context(|| format!("reading {}", file.path.display()))?;
        if is_binary(&bytes) {
            return Ok(Err(BINARY_SKIP.to_owned()));
        }
        let Ok(content) = String::from_utf8(bytes) else {
            return Ok(Err(INVALID_UTF8_SKIP.to_owned()));
        };
        if !self.act_on_generated[file.config_id] && is_generated_source(&content) {
            return Ok(Err(GENERATED_SKIP.to_owned()));
        }
        Ok(Ok(self.cached(file, &content)))
    }

    fn cached(&self, file: &DiscoveredFile, content: &str) -> Measured {
        let settings = Settings::from_config(&self.configs.config(file.config_id).engine_config(
            &file.language,
            "quality",
            Kind::Lint,
        ));
        let mut args = toml::Table::new();
        args.insert("max_parse_bytes".to_owned(), settings.max_parse_bytes.into());
        let digest = ResultCache::format_file_digest(file.language.id(), &file.path, content);
        let key = ResultCache::key(Namespace::Lint, CACHE_ID, &self.version, &args, &digest);
        if let Some(measured) = self
            .cache
            .get(Namespace::Lint, &key)
            .and_then(|bytes| serde_json::from_slice::<Measured>(&bytes).ok())
        {
            return measured;
        }
        let src = SourceFile {
            path: file.path.clone(),
            language: file.language.clone(),
            content: content.into(),
        };
        let measured = quality::measure(&src, &settings);
        if let Ok(bytes) = serde_json::to_vec(&measured)
            && let Err(error) = self.cache.put(Namespace::Lint, &key, &bytes)
        {
            tracing::debug!(path = %file.path.display(), %error, "metrics result not cached");
        }
        measured
    }
}
