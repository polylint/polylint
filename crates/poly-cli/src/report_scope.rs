//! `--report-scope files|hunks|lines [--hunk-context N]`: report only the findings in or near
//! the lines a `--changed-since` range changed (ADR 0092).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use poly_core::LintRun;
use poly_core::Span;
use poly_core::report::{self, LintDocument, RenderError};
use poly_hooks::git::{ChangedHunks, Hunk};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{CommonArgs, EXIT_NOT_VERIFIED, OutputFormat};

/// How much of a changed file a run reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ReportScope {
    /// Every finding in a changed file (what `--changed-since` alone does).
    Files,
    /// Findings that overlap a changed hunk, widened by `--hunk-context` lines on each side.
    Hunks,
    /// Findings whose span intersects an added or modified line.
    Lines,
}

/// A validated `--report-scope` request.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Request {
    mode: ReportScope,
    context: u32,
}

/// What a scoped run did with the findings it found.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Applied {
    request: Request,
    out_of_scope: usize,
}

/// Validate the scope flags into a request; `Ok(None)` when `--report-scope` is absent.
///
/// `--hunk-context` only widens `hunks`, so it is rejected for the other modes instead of being
/// ignored. `clap` already guarantees `--report-scope` comes with `--changed-since`.
pub(crate) fn request(mode: Option<ReportScope>, context: Option<u32>) -> Result<Option<Request>, ExitCode> {
    match (mode, context) {
        (None, _) => Ok(None),
        (Some(mode), Some(_)) if mode != ReportScope::Hunks => Err(fail(&format!(
            "--hunk-context only applies to --report-scope hunks, not {}",
            mode_name(mode)
        ))),
        (Some(mode), context) => Ok(Some(Request {
            mode,
            context: context.unwrap_or(0),
        })),
    }
}

/// Drop the findings outside the requested scope from `run`, counting them.
///
/// Findings with no span (project-level checks) are kept: without a location nothing can place
/// them outside the change. A result the filter empties is dropped, as the runner drops a
/// file with no finding, unless it carries the engine evidence `--debug` asked for.
pub(crate) fn apply(run: &mut LintRun, common: &CommonArgs, request: Request) -> Result<Applied, ExitCode> {
    let mut out_of_scope = 0;
    if request.mode != ReportScope::Files {
        let cwd = std::env::current_dir()
            .map(|dir| poly_hooks::git::canonical_path(&dir))
            .map_err(|e| fail(&format!("resolving the working directory: {e}")))?;
        let rev = common.changed_since.as_deref().unwrap_or_default();
        let to = common.to.as_deref().unwrap_or(crate::changed_since::DEFAULT_TO);
        let hunks = poly_hooks::git::changed_hunks(rev, to, &cwd).map_err(|e| fail(&e.to_string()))?;
        out_of_scope = filter(run, &hunks, &cwd, request);
    }
    let applied = Applied { request, out_of_scope };
    if out_of_scope > 0 {
        eprintln!(
            "note: {out_of_scope} finding(s) outside the {} were not reported (--report-scope {})",
            if request.mode == ReportScope::Lines {
                "changed lines"
            } else {
                "changed hunks"
            },
            mode_name(request.mode),
        );
    }
    Ok(applied)
}

fn filter(run: &mut LintRun, hunks: &ChangedHunks, cwd: &Path, request: Request) -> usize {
    let mut dropped = 0;
    run.results.retain_mut(|result| {
        let ranges = file_ranges(hunks, &absolute(cwd, &result.path), request);
        let before = result.diagnostics.len();
        result
            .diagnostics
            .retain(|d| d.span.is_none_or(|span| intersects(&ranges, span)));
        dropped += before - result.diagnostics.len();
        before == 0 || !result.diagnostics.is_empty() || result.has_engine_evidence()
    });
    dropped
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    // The changed-hunk map is keyed by the same normalised form; a plain `canonicalize()` here
    // would add a Windows verbatim prefix the map's keys do not carry.
    poly_hooks::git::canonical_path(&cwd.join(path))
}

/// The inclusive new-side line ranges findings in `path` may sit in.
fn file_ranges(hunks: &ChangedHunks, path: &Path, request: Request) -> Vec<(u32, u32)> {
    let context = if request.mode == ReportScope::Hunks {
        request.context
    } else {
        0
    };
    hunks
        .get(path)
        .into_iter()
        .flatten()
        .filter_map(|hunk| range(*hunk, request.mode, context))
        .collect()
}

/// The lines one hunk puts in scope.
///
/// A pure deletion has no new-side line. `lines` reports nothing for it; `hunks` takes the two
/// lines the deletion sits between, so a finding the deletion exposed is not hidden.
fn range(hunk: Hunk, mode: ReportScope, context: u32) -> Option<(u32, u32)> {
    let (first, last) = if hunk.count > 0 {
        (hunk.start, hunk.start + hunk.count - 1)
    } else if mode == ReportScope::Hunks {
        (hunk.start.max(1), hunk.start + 1)
    } else {
        return None;
    };
    Some((first.saturating_sub(context).max(1), last.saturating_add(context)))
}

fn intersects(ranges: &[(u32, u32)], span: Span) -> bool {
    let (first, last) = (span.start_line, span.end_line.max(span.start_line));
    ranges.iter().any(|&(start, end)| first <= end && last >= start)
}

fn mode_name(mode: ReportScope) -> &'static str {
    match mode {
        ReportScope::Files => "files",
        ReportScope::Hunks => "hunks",
        ReportScope::Lines => "lines",
    }
}

/// The lint document `document` as the requested format, carrying the scope block and the
/// per-finding markers. Without a scope request this is the unchanged document.
pub(crate) fn render(
    document: LintDocument,
    applied: Option<Applied>,
    format: OutputFormat,
) -> Result<String, RenderError> {
    let Some(applied) = applied else {
        return match format {
            OutputFormat::Toon => report::render_toon(&document),
            _ => report::render_json(&document),
        };
    };
    let document = scoped_document(document, applied)?;
    match format {
        OutputFormat::Toon => report::render_toon(&document),
        _ => report::render_json(&document),
    }
}

fn scoped_document(document: LintDocument, applied: Applied) -> Result<Value, RenderError> {
    let mut document = serde_json::to_value(document).map_err(|e| RenderError::new("json", e))?;
    mark_findings(&mut document);
    if let Some(object) = document.as_object_mut() {
        object.insert(
            "scope".into(),
            json!({
                "report_scope": applied.request.mode,
                "hunk_context": applied.request.context,
                "out_of_scope": applied.out_of_scope,
            }),
        );
    }
    Ok(document)
}

/// Mark each finding `in_scope: true`, and `scope: "project"` when it has no location.
fn mark_findings(document: &mut Value) {
    let Some(results) = document.get_mut("results").and_then(Value::as_array_mut) else {
        return;
    };
    results
        .iter_mut()
        .filter_map(|result| result.get_mut("diagnostics")?.as_array_mut())
        .flatten()
        .filter_map(Value::as_object_mut)
        .for_each(|finding| {
            finding.insert("in_scope".into(), Value::Bool(true));
            if !finding.contains_key("span") {
                finding.insert("scope".into(), json!("project"));
            }
        });
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: --report-scope: {message}");
    ExitCode::from(EXIT_NOT_VERIFIED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_absent_without_a_scope_flag() {
        assert!(request(None, None).expect("valid").is_none());
    }

    #[test]
    fn request_defaults_the_context_to_zero() {
        let request = request(Some(ReportScope::Hunks), None)
            .expect("valid")
            .expect("present");

        assert_eq!((request.mode, request.context), (ReportScope::Hunks, 0));
    }

    #[test]
    fn request_rejects_a_context_for_files_and_lines() {
        assert!(request(Some(ReportScope::Files), Some(2)).is_err());
        assert!(request(Some(ReportScope::Lines), Some(2)).is_err());
        assert!(request(Some(ReportScope::Hunks), Some(2)).is_ok());
    }

    #[test]
    fn a_pure_deletion_is_ignored_by_lines_and_widened_by_hunks() {
        let deletion = Hunk { start: 10, count: 0 };

        assert_eq!(range(deletion, ReportScope::Lines, 0), None);
        assert_eq!(range(deletion, ReportScope::Hunks, 0), Some((10, 11)));
        assert_eq!(range(deletion, ReportScope::Hunks, 3), Some((7, 14)));
        assert_eq!(range(Hunk { start: 0, count: 0 }, ReportScope::Hunks, 0), Some((1, 1)));
    }

    #[test]
    fn a_hunk_context_is_clamped_to_the_first_line() {
        assert_eq!(range(Hunk { start: 2, count: 3 }, ReportScope::Hunks, 5), Some((1, 9)));
    }

    #[test]
    fn a_span_intersects_a_range_that_touches_any_of_its_lines() {
        let span = |start_line, end_line| Span {
            start_line,
            start_col: 1,
            end_line,
            end_col: 1,
        };
        let ranges = [(5, 6)];

        assert!(intersects(&ranges, span(6, 9)));
        assert!(intersects(&ranges, span(1, 5)));
        assert!(!intersects(&ranges, span(7, 9)));
        assert!(!intersects(&ranges, span(1, 4)));
        assert!(!intersects(&[], span(5, 5)));
    }

    #[test]
    fn a_finding_without_a_span_is_marked_project_and_every_finding_in_scope() {
        let mut document = json!({"results": [{"diagnostics": [
            {"title": "located", "span": {"start_line": 1}},
            {"title": "project wide"},
        ]}]});

        mark_findings(&mut document);

        let findings = &document["results"][0]["diagnostics"];
        assert_eq!(findings[0]["in_scope"], json!(true));
        assert_eq!(findings[0].get("scope"), None);
        assert_eq!(findings[1]["in_scope"], json!(true));
        assert_eq!(findings[1]["scope"], json!("project"));
    }
}
