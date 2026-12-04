//! Whether a native tool's non-zero exit means "this input does not parse".
//!
//! A formatter is handed stdin and cannot say so structurally, so the only evidence is what it
//! writes to stderr. Every tool in the table reports a parse failure by locating a line and column
//! in the piped input (`<stdin>` for most, `<standard input>` for `gofmt`), and reports a genuine
//! failure — an unknown option, a missing toolchain component, a crash — without such a position.
//! Matching that shape is what keeps a tool that never started from being reported as a file that
//! does not parse.
//!
//! The caller answers a match with [`Declined`](poly_engine_api::declined::Declined), which the
//! runner reports as a skipped file rather than a run error, the same contract `ruff` and `air`
//! follow for their own parsers.

/// The names a tool gives the input it read from stdin.
const INPUT_NAMES: [&str; 2] = ["<standard input>", "<stdin>"];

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
pub(crate) fn locates_piped_input(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        INPUT_NAMES.iter().any(|name| {
            line.match_indices(name)
                .any(|(at, _)| has_line_and_column(&line[at + name.len()..]))
        })
    })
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
        ] {
            assert!(locates_piped_input(stderr), "{stderr}");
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
