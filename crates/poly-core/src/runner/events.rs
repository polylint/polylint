//! Streaming one run's progress to a caller-supplied sink: phase boundaries,
//! per-file outcomes, the findings each file kept, and degraded tools.
//!
//! A sink observes and never participates. Every method has a default that
//! ignores the event, nothing it does changes the run, and a run with no sink
//! ([`RunOptions::events`] left `None`) costs one `Option` test per event.

use std::path::Path;
use std::time::{Duration, Instant};

use super::DegradedTool;
use super::types::RunOptions;
use crate::engine::Diagnostic;

/// One coarse phase of a run, as reported to a [`RunEvents`] sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Resolving configs, discovering files and planning engines.
    Planning,
    /// The per-file lint loop.
    Linting,
    /// The per-file format loop.
    Formatting,
    /// Folding the per-file outcomes into the run's report.
    Reporting,
}

/// A [`Phase`] boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseEvent {
    /// The phase began.
    Started,
    /// The phase ended, however it ended: a run that fails still finishes its phase.
    Finished(Duration),
}

/// What became of one discovered file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome<'a> {
    /// Read and checked in this run, after a result-cache lookup missed.
    Checked,
    /// Read and checked in this run without a cache lookup: the cache is disabled, or the file
    /// could not be stat-ed. Counted as neither a hit nor a miss.
    Uncached,
    /// Answered from the result cache without running an engine.
    Cached,
    /// Declined, with the reason the run reports for it.
    Skipped(&'a str),
    /// The run failed on it.
    Errored,
}

/// A sink a caller may install on [`RunOptions::events`] to watch a run.
///
/// Implementations run on the run's worker threads and must be `Send + Sync`.
/// A method that blocks stalls the file or phase reporting it.
pub trait RunEvents: std::fmt::Debug + Send + Sync {
    /// A phase started or finished. Each phase reports one of each, the finish
    /// even when the run fails inside it.
    fn phase(&self, _phase: Phase, _event: PhaseEvent) {}

    /// A discovered file reached its outcome. Called exactly once per
    /// discovered file, cache hits and skips included.
    fn file_done(&self, _file: &Path, _outcome: FileOutcome<'_>) {}

    /// The findings a file kept, after suppression and before sorting.
    /// Suppressed findings never reach a sink.
    fn diagnostics(&self, _file: &Path, _found: &[Diagnostic]) {}

    /// A configured native tool was absent and its files were handled without it.
    fn degraded(&self, _tool: &DegradedTool) {}
}

/// Emits [`PhaseEvent::Started`] now and `Finished` when dropped, so a phase a
/// `?` ends early is still closed.
pub(super) struct EmitPhase<'a> {
    sink: Option<&'a dyn RunEvents>,
    phase: Phase,
    started: Instant,
}

impl<'a> EmitPhase<'a> {
    /// Announce `phase` and start timing it.
    pub(super) fn start(opts: &'a RunOptions, phase: Phase) -> Self {
        let sink = opts.events.as_deref();
        if let Some(sink) = sink {
            sink.phase(phase, PhaseEvent::Started);
        }
        Self {
            sink,
            phase,
            started: Instant::now(),
        }
    }
}

impl Drop for EmitPhase<'_> {
    fn drop(&mut self) {
        if let Some(sink) = self.sink {
            sink.phase(self.phase, PhaseEvent::Finished(self.started.elapsed()));
        }
    }
}

/// Report one file's outcome, when a sink is installed.
pub(super) fn file_done(sink: Option<&dyn RunEvents>, file: &Path, outcome: FileOutcome<'_>) {
    if let Some(sink) = sink {
        sink.file_done(file, outcome);
    }
}

/// Report one file's surviving findings, when it has any and a sink is installed.
pub(super) fn diagnostics(sink: Option<&dyn RunEvents>, file: &Path, found: &[Diagnostic]) {
    if let Some(sink) = sink
        && !found.is_empty()
    {
        sink.diagnostics(file, found);
    }
}

/// Report one degraded tool, when a sink is installed.
pub(super) fn degraded(sink: Option<&dyn RunEvents>, tool: &DegradedTool) {
    if let Some(sink) = sink {
        sink.degraded(tool);
    }
}
