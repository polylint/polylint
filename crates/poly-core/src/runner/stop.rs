//! Where a run notices that it was told to stop (ADR 0100).
//!
//! The run's [`RunControl`](poly_config::RunControl) is pinned on every thread that executes it, so
//! these checks read it without an argument. A stopped run returns [`Stopped`](poly_config::Stopped)
//! as an error, never a partial report a consumer could read as clean.

use std::path::{Path, PathBuf};

use rustc_hash::FxHashSet;

/// Fail with the run's stop reason, if it has one, saying how many files were examined so far.
pub(super) fn checkpoint(examined: impl FnOnce() -> usize) -> anyhow::Result<()> {
    poly_config::run_context::check_stopped().map_err(|reason| poly_config::stopped_after(reason, examined()))
}

/// How many distinct files the run examined: the batch prefill's files plus the per-file loop's
/// outcomes.
///
/// A stopped per-file loop has no outcome for the files it never started, so counting outcomes
/// alone reports fewer files than the prefill already ran an engine over. Counting the union means
/// a file both phases covered is counted once, and the figure means the same thing at every
/// checkpoint.
pub(super) fn examined<'a>(prefilled: &'a FxHashSet<PathBuf>, outcomes: impl IntoIterator<Item = &'a Path>) -> usize {
    let mut seen: FxHashSet<&'a Path> = prefilled.iter().map(PathBuf::as_path).collect();
    seen.extend(outcomes);
    seen.len()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use poly_config::trust::TrustMode;
    use poly_config::{FilesExamined, RunContext, RunControl, Stopped};

    use super::*;

    #[test]
    fn a_stop_during_the_per_file_loop_counts_the_files_the_prefill_examined() {
        let control = RunControl::default();
        control.cancel();
        let context = Arc::new(RunContext::builder(TrustMode::Unenforced).control(control).build());
        let _entered = context.enter();

        let prefilled: FxHashSet<PathBuf> = ["a.sh", "b.sh", "c.sh"].into_iter().map(PathBuf::from).collect();
        // The loop reached "a.sh" — which the prefill also covered, so it counts once — and
        // "d.sh" before the stop.
        let outcomes = [Path::new("a.sh"), Path::new("d.sh")];

        let error = checkpoint(|| examined(&prefilled, outcomes)).expect_err("a cancelled run must stop");
        assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled));
        assert_eq!(
            error.downcast_ref::<FilesExamined>(),
            Some(&FilesExamined(4)),
            "{error:#}"
        );
    }
}
