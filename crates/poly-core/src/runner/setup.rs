//! The inputs a lint run resolves once, before its per-file loop.
//!
//! [`lint_setup`] folds the run's rule packs and per-config policy into a
//! [`LintSetup`] the per-file body reads by index; [`source_rule_packs`] asks the
//! run's [`RunContext`](poly_config::RunContext) for its host-supplied packs.

use std::path::PathBuf;

use crate::filter::{PerFileIgnores, match_bases};
use crate::resolve::ConfigSet;

use super::ctx::LintSetup;
use super::generated::acts_on_generated;
use super::skips::SizeLimits;
use super::types::RunOptions;

/// The run's host-supplied ast-grep rule packs (ADR 0105), or an empty slice when
/// its context carries no source.
pub(super) fn source_rule_packs(opts: &RunOptions) -> anyhow::Result<&[poly_config::RulePack]> {
    match &opts.context {
        Some(context) => context.rule_packs(),
        None => Ok(&[]),
    }
}

/// Per-config lint inputs, resolved once per run rather than once per file.
pub(super) fn lint_setup(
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
        lines: Default::default(),
    }
}
