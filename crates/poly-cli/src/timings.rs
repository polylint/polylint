//! `--timings` / `POLY_TIMINGS`: switching collection on and printing the block.

use poly_core::timings::{PhaseTiming, TimingsReport};

use crate::CommonArgs;

/// Whether `--timings` or `POLY_TIMINGS` asks for the timings block. The variable
/// counts when set to anything but empty, `0` or `false`.
pub(crate) fn requested(common: &CommonArgs) -> bool {
    common.timings
        || std::env::var("POLY_TIMINGS")
            .is_ok_and(|value| !matches!(value.trim(), "" | "0") && !value.trim().eq_ignore_ascii_case("false"))
}

/// Start collecting when requested, before anything worth timing runs.
pub(crate) fn start(common: &CommonArgs) {
    if requested(common) {
        poly_core::timings::enable();
    }
}

/// Print the collected timings to stderr and stop collecting.
///
/// The process collector holds the CLI's own phases — the config load before a
/// run and, for `lint`, the whole-project phase after it — while the run collects
/// its per-file phases and engine calls into its own report. Splicing that report
/// between the CLI's phases prints them in the order they ran.
pub(crate) fn print(common: &CommonArgs, run: Option<&TimingsReport>) {
    if !requested(common) {
        return;
    }
    let own = poly_core::timings::take();
    let report = match run {
        Some(run) => splice(own, run),
        None => own,
    };
    eprint!("{}", report.render());
}

/// `own`'s first phase, then the run's phases and engines, then `own`'s
/// remaining phases: exactly one phase is recorded before a run runs and any
/// others after it.
fn splice(own: TimingsReport, run: &TimingsReport) -> TimingsReport {
    let (before, after) = own.phases.split_at(own.phases.len().min(1));
    let mut phases: Vec<PhaseTiming> = Vec::with_capacity(own.phases.len() + run.phases.len());
    phases.extend_from_slice(before);
    phases.extend_from_slice(&run.phases);
    phases.extend_from_slice(after);
    TimingsReport {
        phases,
        engines: run.engines.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Probe {
        #[command(flatten)]
        common: CommonArgs,
    }

    #[test]
    fn the_flag_requests_timings() {
        let probe = Probe::parse_from(["probe", "--timings"]);
        assert!(requested(&probe.common));
    }
}
