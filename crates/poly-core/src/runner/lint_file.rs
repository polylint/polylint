//! The per-file lint step: probe the stat fast path, read and vet the input, run
//! the engines, apply fixes, and record the verdict.

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use poly_cache::{ContentDigest, SourceLines, Verdict};

use super::ctx::LintCtx;
use super::edits::apply_edits;
use super::fast::{Outcome, Probe, Resolution, SelectedQuality, lint_skip_reason, replayed_lint_result};
use super::generated::{invalid_utf8_result, lint_skip_result};
use super::lint_pass::{LintPass, PassInputs, lint_content};
use super::plan::EnginePlan;
use super::skips::{BINARY_SKIP, GENERATED_SKIP, LOCKFILE_SKIP, is_lock_file};
use super::types::LintResult;
use super::write::write_atomic_if_unchanged;
use crate::discover::DiscoveredFile;
use crate::engine::{Diagnostic, Edit};
use crate::filter::suppressed::SuppressedDiagnostic;
use crate::filter::{
    PerFileIgnores, Suppressions, is_binary, is_generated_source, is_hash_stamped_source, relative_for_match,
};

/// Maximum autofix passes per file: applying a fix can surface or resolve
/// others, so re-lint until stable, but cap to guarantee termination.
const MAX_FIX_PASSES: usize = 5;

/// A file's findings after the engines ran, with the suppression state the fix
/// passes keep updating.
struct Linted {
    pass: LintPass,
    suppressed: Vec<SuppressedDiagnostic>,
    directives: Suppressions,
}

/// Inline `poly: allow[…]` directives (ADR 0028) and `[per-file-ignores]`
/// applied to one file's findings.
struct FindingFilter<'a> {
    path: &'a Path,
    ignores: &'a PerFileIgnores,
    rel: Option<String>,
}

impl<'a> FindingFilter<'a> {
    fn new(ctx: &'a LintCtx, f: &'a DiscoveredFile) -> Self {
        let ignores = &ctx.setup.ignores[f.config_id];
        let rel = (!ignores.is_empty()).then(|| relative_for_match(&f.path, &ctx.setup.ignore_bases[f.config_id]));
        Self {
            path: &f.path,
            ignores,
            rel,
        }
    }

    /// Directives are rebuilt from the content they are applied to: a fix pass
    /// rewrites the file, so directive and target line numbers shift. The gate
    /// inside `Suppressions::parse` is a single substring scan, so a file
    /// without a directive — nearly all of them — pays that and nothing else.
    ///
    /// Inline suppression runs before `[per-file-ignores]` so the `lazy-ignore`
    /// findings it appends are themselves silenceable by config while staying
    /// immune to the directives that produced them. The two filters are
    /// independent retains, so this order does not change which real diagnostics
    /// survive.
    ///
    /// `out` is cleared rather than appended to, because the fix loop calls this
    /// once per pass over freshly re-linted diagnostics: appending would report
    /// one suppression per pass for a finding that was suppressed once.
    fn apply(
        &self,
        suppressions: &Suppressions,
        diagnostics: &mut Vec<Diagnostic>,
        out: &mut Vec<SuppressedDiagnostic>,
    ) {
        out.clear();
        if !suppressions.is_empty() {
            suppressions.apply(self.path, diagnostics, out);
        }
        if let Some(rel) = &self.rel {
            self.ignores.apply(rel, self.path, diagnostics, out);
        }
    }
}

fn record(ctx: &LintCtx, probed: Option<(&Probe, ContentDigest)>, outcome: Outcome) {
    if let (Some(fast), Some((probe, digest))) = (ctx.fast, probed) {
        fast.record(probe, digest, outcome);
    }
}

pub(super) fn lint_one<'f>(
    ctx: &LintCtx<'_, 'f>,
    f: &DiscoveredFile,
    resolution: Resolution<'f>,
) -> anyhow::Result<LintResult> {
    if is_lock_file(&f.path) {
        return Ok(lint_skip_result(f, LOCKFILE_SKIP));
    }
    let filter = FindingFilter::new(ctx, f);
    let probe = match probe_cache(ctx, f, &filter, resolution) {
        ControlFlow::Break(result) => return Ok(result),
        ControlFlow::Continue(probe) => probe,
    };
    let original = match read_input(ctx, f, probe.as_ref())? {
        ControlFlow::Break(result) => return Ok(result),
        ControlFlow::Continue(original) => original,
    };
    let quality = SelectedQuality::of(ctx.plan, f, original.len());
    let skipped = lint_skip_reason(ctx.plan, f, ctx.externally_linted, quality);
    let engine_plans = ctx.plan.engines(f.config_id, &f.language);
    // One hash: reusing recorded segments and recording the verdict both key on the digest.
    let probed = probe
        .as_ref()
        .map(|probe| (probe, ContentDigest::of(original.as_bytes())));
    let mut linted = run_engines(ctx, f, &filter, engine_plans, &original, probed);

    let error = linted.pass.failure();

    // Match `format_one`: protect hash-stamped bytes so rewriting cannot put
    // the generator's verifier into a regeneration loop. A bare `DO NOT EDIT`
    // banner only announces provenance and has no checksum to preserve.
    // `--fix-generated` opts back in.
    let stamped = is_hash_stamped_source(&original);
    let generated = ctx.fix && !ctx.fix_generated && stamped;
    let mut fixed = 0usize;
    let content: Cow<'_, str> = if ctx.fix && !generated && error.is_none() {
        let (applied, content) = apply_fixes(ctx, f, &filter, engine_plans, &original, &mut linted)?;
        fixed = applied;
        Cow::Owned(content)
    } else {
        Cow::Borrowed(&original)
    };
    let Linted {
        pass: LintPass {
            diagnostics,
            debug,
            payloads,
            ..
        },
        suppressed,
        directives,
    } = linted;
    let fix_withheld_generated = generated
        && diagnostics
            .iter()
            .any(|d| !d.applicable_edits(ctx.unsafe_fixes).is_empty());
    if fix_withheld_generated {
        tracing::debug!(path = %f.path.display(), "skipping --fix on generated file");
    }
    // The lines this run's findings point at, taken from the content it judged rather than read
    // back from disk: stamping needs the text of each finding's first line, and the run either has
    // the file (it just linted it) or the record it replayed has the lines.
    let lines = Arc::new(crate::finding_ids::source_lines(&diagnostics, &content));
    if !lines.is_empty() {
        ctx.setup.lines.insert(&f.path, Arc::clone(&lines));
    }
    // A stamped file is never recorded: replaying it would have to reproduce the
    // `--fix` withholding, which is a property of the run, not of the bytes.
    if fixed == 0 && !stamped && error.is_none() && quality.may_record() {
        record_verdict(ctx, probed, payloads, directives.is_empty(), lines);
    }

    Ok(LintResult {
        path: f.path.clone(),
        config: f.config_id,
        diagnostics,
        suppressed,
        fix_withheld_generated,
        fixed,
        skipped: skipped.filter(|_| error.is_none()),
        error,
        debug,
    })
}

/// Answer from the stat fast path when it can; otherwise hand back the probe
/// needed to record this file's verdict later.
fn probe_cache<'f>(
    ctx: &LintCtx<'_, 'f>,
    f: &DiscoveredFile,
    filter: &FindingFilter,
    resolution: Resolution<'f>,
) -> ControlFlow<LintResult, Option<Probe<'f>>> {
    let Some(fast) = ctx.fast else {
        return ControlFlow::Continue(None);
    };
    match resolution {
        Resolution::Hit(record) if record.verdict == Verdict::Binary => {
            ControlFlow::Break(lint_skip_result(f, BINARY_SKIP))
        }
        Resolution::Hit(record) => {
            if let Some(mut diagnostics) = fast.decode(f, &record) {
                let mut suppressed = Vec::new();
                filter.apply(&Suppressions::default(), &mut diagnostics, &mut suppressed);
                // The recording run stored the lines its findings point at, so this run stamps
                // their fingerprints without opening the file.
                if !record.lines.is_empty() {
                    ctx.setup.lines.insert(&f.path, Arc::clone(&record.lines));
                }
                return ControlFlow::Break(replayed_lint_result(
                    f,
                    diagnostics,
                    suppressed,
                    lint_skip_reason(
                        ctx.plan,
                        f,
                        ctx.externally_linted,
                        SelectedQuality::of_record(ctx.plan, f),
                    ),
                ));
            }
            ControlFlow::Continue(fast.probe(f))
        }
        Resolution::Miss(missed) => ControlFlow::Continue(Some(missed)),
        Resolution::Unavailable => ControlFlow::Continue(None),
    }
}

/// Read the file and apply the guards that decide whether it is linted at all:
/// size limit, binary, UTF-8, and `[discovery] generated`.
///
/// The content is returned as the run's shared `Arc<str>`, so the lint pass hands
/// the engines a handle on it rather than copying the file a second time.
fn read_input(
    ctx: &LintCtx,
    f: &DiscoveredFile,
    probe: Option<&Probe>,
) -> anyhow::Result<ControlFlow<LintResult, Arc<str>>> {
    if let Some(skip) = ctx
        .setup
        .size_limits
        .skip_reason(f.config_id, probe.map(|p| p.size()), &f.path)
    {
        return Ok(ControlFlow::Break(lint_skip_result(f, &skip)));
    }
    // The batch that covered this file already read it; judge exactly the bytes it
    // did rather than read the file a second time. The prefill's entry is pass one's
    // input, so this is the same `Arc` the batch handed its engine. `None` leaves the
    // read to this pass, as before.
    let prefetched = ctx.prefilled.content(&f.path);
    // An empty placeholder when the prefill holds the bytes; always initialized, so the
    // decode below moves a binding the compiler can see is set on either path.
    let (prefetched, read) = match prefetched {
        Some(content) => (Some(content), Vec::new()),
        None => (
            None,
            crate::source_tree::read_bytes(&f.path).with_context(|| format!("reading {}", f.path.display()))?,
        ),
    };
    let bytes: &[u8] = match &prefetched {
        Some(content) => content.as_bytes(),
        None => &read,
    };
    if !crate::source_tree::has_filesystem()
        && let Some(skip) = ctx
            .setup
            .size_limits
            .skip_reason(f.config_id, Some(bytes.len() as u64), &f.path)
    {
        return Ok(ControlFlow::Break(lint_skip_result(f, &skip)));
    }
    // Asked before the decode, because the decode cannot tell the two apart:
    // a compiled artifact and a corrupted source file both fail
    // `String::from_utf8`, and only the second is something to report.
    if is_binary(bytes) {
        tracing::debug!(path = %f.path.display(), "not linting binary file");
        let probed = probe.map(|probe| (probe, ContentDigest::of(bytes)));
        record(ctx, probed, Outcome::binary());
        return Ok(ControlFlow::Break(lint_skip_result(f, BINARY_SKIP)));
    }
    let original = match prefetched {
        Some(content) => content,
        None => match String::from_utf8(read) {
            Ok(content) => Arc::from(content),
            Err(error) => return Ok(ControlFlow::Break(invalid_utf8_result(f, error.utf8_error()))),
        },
    };
    // `[discovery] generated = false` (opt-out; the default is `true`). The bool
    // is tested first so the default path pays one indexed load and never scans
    // the header.
    //
    // It wins over `--fix-generated`, which governs only whether a file poly did
    // check may be rewritten: with the opt-out on there is nothing to fix, so
    // asking to fix more cannot opt the file back into being linted.
    if !ctx.setup.act_on_generated[f.config_id] && is_generated_source(&original) {
        tracing::debug!(path = %f.path.display(), "not linting generated file");
        return Ok(ControlFlow::Break(lint_skip_result(f, GENERATED_SKIP)));
    }
    Ok(ControlFlow::Continue(original))
}

fn run_engines(
    ctx: &LintCtx,
    f: &DiscoveredFile,
    filter: &FindingFilter,
    engine_plans: &[EnginePlan],
    original: &Arc<str>,
    probed: Option<(&Probe, ContentDigest)>,
) -> Linted {
    let reuse = probed.map_or_else(Vec::new, |(probe, digest)| probe.reusable(digest));
    let mut pass = lint_content(
        f,
        engine_plans,
        original,
        &reuse,
        PassInputs {
            collect_debug: ctx.collect_debug,
            keep: probed.is_some(),
            prefilled: ctx.prefilled,
            timings: ctx.timings,
        },
    );
    let mut suppressed: Vec<SuppressedDiagnostic> = Vec::new();
    let directives = Suppressions::parse(original);
    filter.apply(&directives, &mut pass.diagnostics, &mut suppressed);
    Linted {
        pass,
        suppressed,
        directives,
    }
}

/// Apply autofixes, re-linting until stable, and write the result back.
///
/// Returns the number of diagnostics whose edits were committed, and the content the last pass
/// judged (the caller stamps its findings from those lines). Counted across passes rather than
/// derived from the drop in diagnostic count: applying one fix can surface another, so a
/// before/after delta would understate (or invert) what the run actually did.
fn apply_fixes(
    ctx: &LintCtx,
    f: &DiscoveredFile,
    filter: &FindingFilter,
    engine_plans: &[EnginePlan],
    original: &Arc<str>,
    linted: &mut Linted,
) -> anyhow::Result<(usize, String)> {
    let mut fixed = 0usize;
    let mut content = original.to_string();
    for _ in 0..MAX_FIX_PASSES {
        let edit_groups: Vec<&[Edit]> = linted
            .pass
            .diagnostics
            .iter()
            .map(|d| d.applicable_edits(ctx.unsafe_fixes))
            .filter(|edits| !edits.is_empty())
            .collect();
        match apply_edits(&content, &edit_groups) {
            Some((next, applied)) if next != content => {
                content = next;
                fixed += applied;
                // A fix pass judges rewritten bytes, which are not the read content the run
                // already holds as an `Arc`, so this one copy is the pass's own.
                let rewritten: Arc<str> = Arc::from(content.as_str());
                let next = lint_content(
                    f,
                    engine_plans,
                    &rewritten,
                    &[],
                    PassInputs {
                        collect_debug: ctx.collect_debug,
                        keep: false,
                        prefilled: ctx.prefilled,
                        timings: ctx.timings,
                    },
                );
                // Nothing is written yet, so a pass that could not judge the rewrite discards it.
                if let Some(failure) = next.failure() {
                    anyhow::bail!(failure);
                }
                linted.pass.diagnostics = next.diagnostics;
                filter.apply(
                    &Suppressions::parse(&content),
                    &mut linted.pass.diagnostics,
                    &mut linted.suppressed,
                );
                linted.pass.debug = next.debug;
            }
            _ => break,
        }
    }
    if content != **original {
        write_atomic_if_unchanged(&f.path, original, &content)?;
    }
    Ok((fixed, content))
}

fn record_verdict(
    ctx: &LintCtx,
    probed: Option<(&Probe, ContentDigest)>,
    payloads: Vec<Vec<u8>>,
    replayable: bool,
    lines: Arc<SourceLines>,
) {
    let found_nothing = payloads.iter().all(Vec::is_empty);
    record(
        ctx,
        probed,
        Outcome {
            verdict: if found_nothing {
                Verdict::Clean
            } else {
                Verdict::Diagnostics
            },
            replayable,
            payloads,
            lines,
        },
    );
}
