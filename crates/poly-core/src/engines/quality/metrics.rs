//! `file-too-long`, `function-too-long`, `type-too-long`, and
//! `too-many-parameters`: the simple size/count metrics, plus the diagnostic
//! builders shared with `nesting`/`complexity` findings.

use tree_sitter::Node;

use super::definitions::{self, DefKind};
use super::settings::Settings;
use crate::engine::{Diagnostic, SourceFile};
use crate::engines::line_index::LineIndex;
use crate::language::Language;

/// Whether a file's length is a code-quality signal. Prose and data formats grow by design (a
/// changelog, a lock-like YAML, a JSON fixture) and are not split the way code is.
pub fn file_length_applies(language: &Language) -> bool {
    !matches!(
        language,
        Language::Markdown
            | Language::Mdx
            | Language::Yaml
            | Language::Toml
            | Language::Json
            | Language::Jsonc
            | Language::Dotenv
            | Language::Ini
    ) && !matches!(language, Language::Other(name) if matches!(name.as_str(), "text" | "csv" | "tsv" | "vimdoc" | "po" | "diff" | "properties"))
}

/// `file-too-long`: a pure line count, so it applies to every code language
/// regardless of parse support (never deferred — see `family` module docs).
pub fn check_file_too_long(src: &SourceFile, threshold: i64, out: &mut Vec<Diagnostic>) {
    if !file_length_applies(&src.language) {
        return;
    }
    let lines = count_lines(&src.content);
    if (lines as i64) <= threshold {
        return;
    }
    out.push(diagnostic(
        "file-too-long",
        format!("file is {lines} lines (max {threshold})"),
        1,
        1,
        lines as u32,
        1,
        measured(lines, threshold, "lines", None),
    ));
}

pub(super) fn count_lines(content: &str) -> usize {
    if content.is_empty() {
        return 0;
    }
    let newlines = content.bytes().filter(|&b| b == b'\n').count();
    if content.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

/// `function-too-long`, `type-too-long`, and `too-many-parameters`: all three
/// come from the same Tags-query definition list, so they are computed
/// together per file.
pub fn check_definitions(
    grammar: &str,
    root: Node,
    content: &str,
    language: &Language,
    settings: &Settings,
    out: &mut Vec<Diagnostic>,
) {
    let need_function = settings.function_too_long.enabled
        || (settings.too_many_parameters.enabled
            && !super::family::is_deferred(super::family::Rule::TooManyParameters, language));
    let need_type = settings.type_too_long.enabled;
    if !need_function && !need_type {
        return;
    }

    let Some(defs) = definitions::collect(grammar, root, content.as_bytes()) else {
        return;
    };

    for def in defs {
        let lines = def.end_row - def.start_row + 1;
        let symbol = super::symbol::text(content, def.name);
        match def.kind {
            DefKind::Function => {
                if settings.function_too_long.enabled && (lines as i64) > settings.function_too_long.threshold {
                    out.push(diagnostic(
                        "function-too-long",
                        format!(
                            "function is {lines} lines (max {})",
                            settings.function_too_long.threshold
                        ),
                        (def.start_row + 1) as u32,
                        1,
                        (def.end_row + 1) as u32,
                        1,
                        measured(lines, settings.function_too_long.threshold, "lines", symbol),
                    ));
                }
                if settings.too_many_parameters.enabled
                    && !super::family::is_deferred(super::family::Rule::TooManyParameters, language)
                    && let Some(count) = def.param_count
                    && (count as i64) > settings.too_many_parameters.threshold
                {
                    out.push(diagnostic(
                        "too-many-parameters",
                        format!(
                            "function has {count} parameters (max {})",
                            settings.too_many_parameters.threshold
                        ),
                        (def.start_row + 1) as u32,
                        1,
                        (def.start_row + 1) as u32,
                        1,
                        measured(count, settings.too_many_parameters.threshold, "params", symbol),
                    ));
                }
            }
            DefKind::Type => {
                if settings.type_too_long.enabled && (lines as i64) > settings.type_too_long.threshold {
                    out.push(diagnostic(
                        "type-too-long",
                        format!("type is {lines} lines (max {})", settings.type_too_long.threshold),
                        (def.start_row + 1) as u32,
                        1,
                        (def.end_row + 1) as u32,
                        1,
                        measured(lines, settings.type_too_long.threshold, "lines", symbol),
                    ));
                }
            }
        }
    }
}

/// `nesting::NestingFinding` only carries byte offsets (a whole-tree walk has
/// no reason to track rows), so this converts to a 1-based [`Span`] against
/// `index`'s text the same way `engines/uncomment.rs::span_of` does.
///
/// `max` is the configured ceiling, reported alongside the measured depth so
/// the message names the threshold a reader would have to change.
pub fn nesting_diagnostic(
    finding: &super::nesting::NestingFinding,
    index: &LineIndex<'_>,
    content: &str,
    max: i64,
) -> Diagnostic {
    Diagnostic {
        engine: "quality".to_owned(),
        code: Some("nesting-too-deep".to_owned()),
        severity: crate::engine::Severity::Warning,
        title: format!("nesting depth is {} (max {max})", finding.depth),
        description: Some("extract a helper function to flatten this branch".to_owned()),
        span: Some(span_of(index, finding.start_byte, finding.end_byte)),
        url: None,
        fix: Vec::new(),
        metadata: measured(
            finding.depth,
            max,
            "depth",
            super::symbol::text(content, finding.symbol),
        ),
    }
}

/// Like [`nesting_diagnostic`], the configured ceiling is carried into the
/// title. Every other rule in this tier reports `is N (max M)`; without `M` a
/// reader is told their function is too complex but not what number to write
/// in `poly.toml`, nor how far over it they are.
pub fn complexity_diagnostic(
    finding: &super::complexity::ComplexityFinding,
    index: &LineIndex<'_>,
    content: &str,
    max: i64,
) -> Diagnostic {
    Diagnostic {
        engine: "quality".to_owned(),
        code: Some("cyclomatic-complexity".to_owned()),
        severity: crate::engine::Severity::Warning,
        title: format!("cyclomatic complexity is {} (max {max})", finding.complexity),
        description: Some("split this function into smaller pieces".to_owned()),
        span: Some(span_of(index, finding.start_byte, finding.end_byte)),
        url: None,
        fix: Vec::new(),
        metadata: measured(
            finding.complexity,
            max,
            "complexity",
            super::symbol::text(content, finding.symbol),
        ),
    }
}

/// The `value`, `threshold`, `unit` and (for a function or type) `symbol` metadata keys every
/// measured-value finding carries beside its title.
fn measured(
    value: usize,
    threshold: i64,
    unit: &str,
    symbol: Option<&str>,
) -> std::collections::BTreeMap<String, String> {
    let mut metadata = std::collections::BTreeMap::from([
        ("value".to_owned(), value.to_string()),
        ("threshold".to_owned(), threshold.to_string()),
        ("unit".to_owned(), unit.to_owned()),
    ]);
    if let Some(symbol) = symbol {
        metadata.insert("symbol".to_owned(), symbol.to_owned());
    }
    metadata
}

/// Build a 1-based [`crate::engine::Span`] covering the byte range
/// `[start, end)` of `index`'s text, with character columns. Mirrors
/// `engines/uncomment.rs::span_of`.
pub(super) fn span_of(index: &LineIndex<'_>, start: usize, end: usize) -> crate::engine::Span {
    index.span(start, end)
}

fn diagnostic(
    code: &str,
    title: String,
    start_line: u32,
    start_col: u32,
    end_line: u32,
    end_col: u32,
    metadata: std::collections::BTreeMap<String, String>,
) -> Diagnostic {
    Diagnostic {
        engine: "quality".to_owned(),
        code: Some(code.to_owned()),
        severity: crate::engine::Severity::Warning,
        title,
        description: None,
        span: Some(crate::engine::Span {
            start_line,
            start_col,
            end_line,
            end_col,
        }),
        url: None,
        fix: Vec::new(),
        metadata,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn file(content: &str) -> SourceFile {
        SourceFile {
            path: PathBuf::from("f.txt"),
            language: Language::Other("txt".to_owned()),
            content: Arc::from(content),
        }
    }

    #[test]
    fn counts_lines_with_and_without_trailing_newline() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\nb\n"), 2);
        assert_eq!(count_lines("a\nb"), 2);
    }

    #[test]
    fn flags_a_file_over_the_threshold() {
        let content = "x\n".repeat(5);
        let src = file(&content);
        let mut out = Vec::new();
        check_file_too_long(&src, 3, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].code.as_deref(), Some("file-too-long"));
    }

    #[test]
    fn does_not_flag_a_file_at_the_threshold() {
        let content = "x\n".repeat(3);
        let src = file(&content);
        let mut out = Vec::new();
        check_file_too_long(&src, 3, &mut out);
        assert!(
            out.is_empty(),
            "strict > threshold, so exactly-at-threshold must not fire"
        );
    }

    #[test]
    fn span_columns_count_characters() {
        let src = "é = 1\n日本 = 2";
        let index = LineIndex::new(src);
        let start = src.find('=').unwrap();
        let span = span_of(&index, start, src.len());
        assert_eq!((span.start_line, span.start_col), (1, 3));
        assert_eq!((span.end_line, span.end_col), (2, 7));
    }
}
