//! Whether a native tool's non-zero exit means "this input does not parse".
//!
//! A formatter is handed stdin and cannot say so structurally, so the only evidence is what it
//! writes to stderr. Nearly every tool in the table reports a parse failure by locating a line and
//! column in the piped input — `<stdin>` for most, `<standard input>` for `gofmt`, and
//! `line <line>, column <column> of .:` for `dart format` — and reports a genuine failure — an
//! unknown option, a missing toolchain component, a crash — without such a position. Matching that
//! shape is what keeps a tool that never started from being reported as a file that does not parse.
//! `styler` is the exception: R reports a parse failure as a plain nonzero exit, which its spec
//! documents as a per-file error rather than a decline.
//!
//! The caller answers a match with [`Declined`](poly_engine_api::declined::Declined), which the
//! runner reports as a skipped file rather than a run error, the same contract `ruff` and `air`
//! follow for their own parsers.

/// The names a tool gives the input it read from stdin.
const INPUT_NAMES: [&str; 2] = ["<standard input>", "<stdin>"];

/// The name `dart format` gives the input it read from stdin.
///
/// It is handed no path on the piped route, and `dart_style` labels that source with the empty
/// path, which it renders as `.` (`line 2, column 11 of .: Expected an identifier.`). Verified
/// against Dart 3.13.7 through 3.14.2: a parse error naming a real file prints that path instead,
/// so requiring exactly `.` is what keeps a batch-path message from reading as piped input.
const DART_STDIN_NAME: &str = ".";

/// Whether `stderr` locates a position inside the piped input.
///
/// Accepted shapes, all observed from the wrapped tools:
///
/// - `gofmt`: `<standard input>:79:1: expected declaration, found ch`
/// - `rustfmt`: ` --> <stdin>:2:13`
/// - `shfmt`: `<standard input>:1:1: \`if\``
/// - `zig fmt`: `<stdin>:1:11: error: expected expression, found ';'`
/// - `google-java-format` / `ktfmt`: `<stdin>:1:18: error: illegal start of type`
/// - `swift-format`: `/private/tmp/<stdin>:1:8: error: expected ')'`
/// - `gleam format`: `  ┌─ <stdin>:1:14`
/// - `dart format`: `line 2, column 11 of .: Expected an identifier.`
pub(crate) fn locates_piped_input(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        dart_locates_piped_input(line)
            || INPUT_NAMES.iter().any(|name| {
                line.match_indices(name)
                    .any(|(at, _)| has_line_and_column(&line[at + name.len()..]))
            })
    })
}

/// Whether `line` is `dart format`'s `line <line>, column <column> of .: <message>`.
///
/// Dart prints the position in prose instead of after the input name, so
/// [`has_line_and_column`] cannot answer it; the name is still required to be the one Dart gives
/// stdin, never a path a batch run named.
fn dart_locates_piped_input(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("line ") else {
        return false;
    };
    let Some((line_number, rest)) = rest.split_once(", column ") else {
        return false;
    };
    let column_digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if !is_digits(line_number) || column_digits == 0 {
        return false;
    }
    rest[column_digits..]
        .strip_prefix(" of ")
        .and_then(|rest| rest.strip_prefix(DART_STDIN_NAME))
        .is_some_and(|rest| rest.starts_with(':'))
}

/// Whether `rest` begins with `:<line>:<column>`, the position every tool prints after the name.
///
/// The column has no fixed terminator: `rustfmt` prints ` --> <stdin>:2:13` and stops there, while
/// the others print `<stdin>:1:11: error: …`. Only the digits are matched.
fn has_line_and_column(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix(':') else {
        return false;
    };
    let Some((line, rest)) = rest.split_once(':') else {
        return false;
    };
    is_digits(line) && rest.bytes().take_while(|byte| byte.is_ascii_digit()).count() > 0
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::locates_piped_input;

    #[test]
    fn every_wrapped_tools_parse_error_is_recognised() {
        for stderr in [
            "<standard input>:79:1: expected declaration, found ch",
            "error: expected expression, found `;`\n --> <stdin>:2:13\n  |\n2 |     let x = ;",
            "<standard input>:1:1: `if` statement must end with `fi`",
            "<stdin>:1:11: error: expected expression, found ';'",
            "<stdin>:1:18: error: illegal start of type",
            "<stdin>:1:7: error: Expecting ')'",
            "/private/tmp/<stdin>:1:8: error: expected ')' to end parameter clause",
            "error: Syntax error\n  \u{250c}\u{2500} <stdin>:1:14\n  \u{2502}",
            "Could not format because the source could not be parsed:\n\nline 2, column 11 of .: Expected an identifier.",
        ] {
            assert!(locates_piped_input(stderr), "{stderr}");
        }
    }

    /// Dart prints the position in prose rather than after the input name, and names stdin `.`.
    /// A parse error about a *named* file — what a batch run produces — is not piped input.
    #[test]
    fn darts_prose_position_is_only_a_parse_error_for_its_stdin_name() {
        assert!(locates_piped_input("line 2, column 11 of .: Expected an identifier."));
        for stderr in [
            "line 2, column 11 of ./x.dart: Expected an identifier.",
            "line 2, column 11 of /tmp/x.dart: Expected an identifier.",
            "line 2, column 11 of stdin: Expected an identifier.",
            "line 2, column 11 of .",
            "line 2 of .: Expected an identifier.",
            "line two, column 11 of .: Expected an identifier.",
        ] {
            assert!(!locates_piped_input(stderr), "{stderr}");
        }
    }

    #[test]
    fn a_failure_that_never_reached_the_input_is_not_a_parse_error() {
        for stderr in [
            "error: 'rustfmt' is not installed for the toolchain 'nightly-2026-11-18-aarch64-apple-darwin'.",
            "unknown key bogus_key",
            "thread 'main' panicked at src/main.rs:12:5:",
            "error: no such file or directory",
            // A position with no line/column pair is not the shape this matches.
            "<stdin>: error: something broke",
            "<stdin>:12: error: only a line",
        ] {
            assert!(!locates_piped_input(stderr), "{stderr}");
        }
        assert!(!locates_piped_input(""));
    }
}
