//! The per-engine `--debug` record: where each engine's answer for a file came
//! from (ran, the result cache, or a batched invocation) and how long it took.

use super::fast::{SelectedQuality, quality_check};
use super::plan::EnginePlan;
use super::types::{EngineDebug, RunDebug};
use crate::discover::DiscoveredFile;

/// Where one engine's answer for a file came from, for its [`EngineDebug`] record.
#[derive(Clone, Copy)]
pub(super) enum DebugSource {
    /// The engine ran on this file, starting at this instant.
    Ran(std::time::Instant),
    /// The content-hash cache answered; the engine did not run.
    CacheHit,
    /// A batched invocation in this run answered for this file among others.
    Batched,
}

/// Append one [`EngineDebug`] record when debug collection is active.
///
/// `linted` is the file and its size when the engine was asked to lint it, so the record can say that
/// the engine had nothing to check it with. An engine whose own file filter excludes the path never
/// worked on it and gets no record. A formatter that stands down has a fallback that did run.
pub(super) fn push_engine_debug(
    debug: Option<&mut RunDebug>,
    plan: &EnginePlan,
    linted: Option<(&DiscoveredFile, usize)>,
    source: DebugSource,
) {
    if let Some(debug) = debug {
        if linted.is_some_and(|(file, _)| !plan.engine.applies_to_path(&file.path)) {
            return;
        }
        let duration_ms = match source {
            DebugSource::Ran(start) => start.elapsed().as_secs_f64() * 1000.0,
            DebugSource::CacheHit | DebugSource::Batched => 0.0,
        };
        let idle = linted.is_some_and(|(file, size)| {
            plan.runs_no_rules()
                || plan.engine.missing_tool(&file.language, &plan.config).is_some()
                || (plan.engine.name() == "quality" && quality_check(plan, file, size) == SelectedQuality::Idle)
        });
        debug.engines.push(EngineDebug {
            engine: plan.engine.name().to_owned(),
            version: plan.engine.version().to_owned(),
            duration_ms,
            cache_hit: matches!(source, DebugSource::CacheHit),
            batched: matches!(source, DebugSource::Batched),
            idle,
        });
    }
}
