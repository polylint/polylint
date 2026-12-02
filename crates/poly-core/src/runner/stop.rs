//! Where a run notices that it was told to stop (ADR 0084).
//!
//! The run's [`RunControl`](poly_config::RunControl) is pinned on every thread that executes it, so
//! these checks read it without an argument. A stopped run returns [`Stopped`](poly_config::Stopped)
//! as an error, never a partial report a consumer could read as clean.

/// Fail with the run's stop reason, if it has one, saying how many files were examined so far.
pub(super) fn checkpoint(examined: impl FnOnce() -> usize) -> anyhow::Result<()> {
    poly_config::run_context::check_stopped().map_err(|reason| poly_config::stopped_after(reason, examined()))
}
