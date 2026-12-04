//! Process-wide output setup: the `tracing` subscriber and the `--format` choice.
//!
//! Kept out of the crate root so its docs and the format enum do not crowd the
//! command arguments that live there.

use crate::global::{ColorChoice, LogFormat, global};
use crate::progress;

/// Install the process-wide `tracing` subscriber for the CLI binaries at the
/// default verbosity (info-level poly notices). Equivalent to
/// [`init_logging_with(false)`](init_logging_with).
pub fn init_logging() {
    init_logging_with(false);
}

/// Install the process-wide `tracing` subscriber for the CLI binaries.
///
/// Idempotent (first call wins; safe to call from every entry point). Logs to
/// **stderr** so they never pollute `--format json` on stdout. The default
/// filter surfaces poly's own info-level notices — e.g. the "toolchain not
/// found; using the generic tier" fallback — while keeping dependencies quiet.
/// When `debug` is set, the poly crates are widened to `debug` level. `RUST_LOG`
/// always overrides either default.
///
/// Because the subscriber is first-call-wins, callers that honor `--debug` must
/// invoke this **after** argument parsing — see the binary entry points.
pub fn init_logging_with(debug: bool) {
    init_logging_at(debug, false);
}

/// [`init_logging_with`], also honoring `--quiet`: the poly crates drop to
/// warn-only, so info notices such as a recipe tool's download and progress
/// notes are not printed. Warnings and errors still are.
pub fn init_logging_at(debug: bool, quiet: bool) {
    use tracing_subscriber::{EnvFilter, fmt};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        let directives = if debug {
            "warn,poly_core=debug,poly_hooks=debug,poly_cache=debug,poly_cli=debug"
        } else if quiet {
            "warn"
        } else {
            "warn,poly_core=info,poly_hooks=info,poly_cache=info,poly_cli=info"
        };
        EnvFilter::new(directives)
    });
    let ansi = log_ansi(
        global().color,
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        std::env::var_os("NO_COLOR").is_some(),
    );
    // With the `otel` feature the text layer and the exporter share one registry, so a span is
    // one `tracing` span whether or not it is exported. `otel_layer`/`event_layer` are `None`
    // when no endpoint is configured, and an `Option` layer installs nothing.
    #[cfg(feature = "otel")]
    {
        use tracing_subscriber::Layer as _;
        use tracing_subscriber::prelude::*;
        let _ = match global().log_format {
            LogFormat::Text => tracing_subscriber::registry()
                .with(
                    fmt::layer()
                        .with_target(false)
                        .with_ansi(ansi)
                        .with_writer(progress::LogWriter)
                        .with_filter(filter),
                )
                .with(crate::telemetry::otel_layer())
                .with(crate::telemetry::event_layer())
                .try_init(),
            LogFormat::Json => tracing_subscriber::registry()
                .with(fmt::layer().json().with_writer(progress::LogWriter).with_filter(filter))
                .with(crate::telemetry::otel_layer())
                .with(crate::telemetry::event_layer())
                .try_init(),
        };
    }
    #[cfg(not(feature = "otel"))]
    let _ = match global().log_format {
        LogFormat::Text => fmt()
            .with_env_filter(filter)
            .with_target(false)
            .with_ansi(ansi)
            .with_writer(progress::LogWriter)
            .try_init(),
        // One object per line: a log collector parses it, so nothing is styled and the event
        // target is kept to say where a line came from.
        LogFormat::Json => fmt()
            .json()
            .with_env_filter(filter)
            .with_writer(progress::LogWriter)
            .try_init(),
    };
}

/// Whether log lines on stderr carry ANSI styling.
///
/// The subscriber styles unconditionally by default, so escape codes reached a
/// pipe, a CI log and a `--color never` run. Logs follow the same rule as the
/// report: `--color` decides, and under `auto` only a terminal without
/// `NO_COLOR` is styled.
fn log_ansi(choice: ColorChoice, stderr_is_terminal: bool, no_color: bool) -> bool {
    match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => stderr_is_terminal && !no_color,
    }
}

/// Output rendering format.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    /// Colored, human-oriented output.
    Pretty,
    /// JSON.
    Json,
    /// TOON (Token-Oriented Object Notation).
    Toon,
    /// SARIF 2.1.0, for `poly lint` only.
    Sarif,
}

impl OutputFormat {
    /// The error for a command that does not write SARIF, or `Ok` for any other format.
    ///
    /// `OutputFormat` is shared by every command with a `--format` flag, but a SARIF log describes
    /// lint findings only; the other commands call this before they render.
    ///
    /// # Errors
    ///
    /// When the format is [`OutputFormat::Sarif`].
    pub fn reject_sarif(self, command: &str) -> anyhow::Result<()> {
        match self {
            Self::Sarif => anyhow::bail!(
                "`--format sarif` is only supported by `poly lint`, not `poly {command}`; use pretty, json or toon"
            ),
            Self::Pretty | Self::Json | Self::Toon => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_are_styled_only_where_the_report_would_be() {
        assert!(log_ansi(ColorChoice::Auto, true, false));
        assert!(
            !log_ansi(ColorChoice::Auto, false, false),
            "a pipe gets no escape codes"
        );
        assert!(!log_ansi(ColorChoice::Auto, true, true), "NO_COLOR wins under auto");
        assert!(!log_ansi(ColorChoice::Never, true, false));
        assert!(log_ansi(ColorChoice::Always, false, true));
    }
}
