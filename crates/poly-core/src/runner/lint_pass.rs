//! One lint pass over a file's content: run (or reuse) every engine in the plan.

use std::sync::Arc;

use super::batch::LintPrefill;
use super::debug_record::{DebugSource, push_engine_debug};
use super::engine_clock::{EngineClock, note_slow_engine};
use super::fast::decode_payload;
use super::fast::encode_payload;
use super::plan::EnginePlan;
use super::types::RunDebug;
use crate::discover::DiscoveredFile;
use crate::engine::{Diagnostic, SourceFile};
use crate::engine_guard::guard_engine_panic;
use crate::timings::RunTimings;

/// What a lint pass needs from the run besides the file and the engines that judge it.
pub(super) struct PassInputs<'a> {
    /// Collect per-engine cache hit/miss and timing for the run's debug report.
    pub(super) collect_debug: bool,
    /// Return each engine's raw (pre-remap) output for the record.
    pub(super) keep: bool,
    /// A batch result that stands in for running an engine on this content.
    pub(super) prefilled: &'a LintPrefill,
    /// This run's timings, when it collects them.
    pub(super) timings: Option<&'a RunTimings>,
}

/// What one lint pass over a file produced.
#[derive(Debug)]
pub(super) struct LintPass {
    pub(super) diagnostics: Vec<Diagnostic>,
    pub(super) debug: Option<RunDebug>,
    /// Raw per-engine output for the record; empty unless asked to keep it.
    pub(super) payloads: Vec<Vec<u8>>,
    /// The engines that failed on the file, in plan order. The findings beside them are real, but
    /// the pass checked less than it was asked to, so it is never recorded or fixed from.
    pub(super) failures: Vec<anyhow::Error>,
}

impl LintPass {
    /// Every engine failure as one message, when there was any.
    pub(super) fn failure(&self) -> Option<String> {
        let messages: Vec<String> = self.failures.iter().map(|error| format!("{error:#}")).collect();
        (!messages.is_empty()).then(|| messages.join("; "))
    }
}

/// Run every lint-capable engine for the file's language over `content`.
///
/// `reuse` holds, per engine in plan order, the output recorded for these exact
/// bytes under an unchanged engine key, which stands in for running the engine.
/// When `keep` is set the raw (pre-remap) output of every engine is returned for
/// the record. A `prefilled` batch result stands in for running an engine on the
/// same content. When `collect_debug` is set, also returns per-engine cache
/// hit/miss + timing; otherwise that element is `None`.
///
/// The engines run inside one parse-sharing scope (ADR 0057), so linked engines that
/// parse this content under the same grammar (`quality`, `astgrep`) parse it once.
///
/// An engine that fails does not stop the others: what they found stays reportable beside the
/// failure.
///
/// `content` is the run's shared handle on the file's bytes: the [`SourceFile`] the
/// engines see borrows it, so a pass over content already held as an `Arc<str>` copies
/// nothing.
pub(super) fn lint_content(
    f: &DiscoveredFile,
    engine_plans: &[EnginePlan],
    content: &Arc<str>,
    reuse: &[Option<&[u8]>],
    inputs: PassInputs<'_>,
) -> LintPass {
    let PassInputs {
        collect_debug,
        keep,
        prefilled,
        timings,
    } = inputs;
    let _shared_parses = crate::engines::grammar::SharedParses::open();
    let src = SourceFile {
        path: f.path.clone(),
        language: f.language.clone(),
        content: Arc::clone(content),
    };
    let mut all = Vec::new();
    let mut payloads = Vec::new();
    let mut failures = Vec::new();
    let mut debug = collect_debug.then(RunDebug::default);
    for (index, plan) in engine_plans.iter().enumerate() {
        let reused = reuse.get(index).copied().flatten();
        if let Some(payload) = reused
            && let Some(mut diags) = decode_payload(payload)
        {
            push_engine_debug(debug.as_mut(), plan, Some((f, content.len())), DebugSource::CacheHit);
            if keep {
                payloads.push(payload.to_vec());
            }
            if !plan.severity_remap.is_empty() {
                plan.severity_remap.apply(&mut diags);
            }
            all.extend(diags);
            continue;
        }
        // A batch already computed this engine's answer for exactly this
        // content; recomputing it would cost a process spawn.
        if let Some(mut diags) = prefilled.take(&f.path, plan.engine.name(), content) {
            push_engine_debug(debug.as_mut(), plan, Some((f, content.len())), DebugSource::Batched);
            if keep {
                payloads.push(encode_payload(&diags));
            }
            if !plan.severity_remap.is_empty() {
                plan.severity_remap.apply(&mut diags);
            }
            all.extend(diags);
            continue;
        }
        let clock = EngineClock::start();
        // One span per engine call, so a subscriber attributes the time below it to the engine and
        // the file. Disabled-level cost when no subscriber is installed.
        let _engine = tracing::info_span!(
            "engine",
            engine = plan.engine.name(),
            path = %f.path.display(),
            language = %f.language.id()
        )
        .entered();
        let outcome = guard_engine_panic(plan.engine.name(), &f.path, || plan.engine.lint(&src, &plan.config));
        let time = clock.stop();
        note_slow_engine(&f.path, content.len(), plan.engine.name(), time, timings);
        let mut diags = match outcome {
            Ok(diags) => diags,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        push_engine_debug(
            debug.as_mut(),
            plan,
            Some((f, content.len())),
            DebugSource::Ran(clock.started()),
        );
        // Record raw severities so a later config-only remap can be applied
        // identically on both reuse and recompute.
        if keep {
            payloads.push(encode_payload(&diags));
        }
        if !plan.severity_remap.is_empty() {
            plan.severity_remap.apply(&mut diags);
        }
        all.extend(diags);
    }
    LintPass {
        diagnostics: all,
        debug,
        payloads,
        failures,
    }
}
