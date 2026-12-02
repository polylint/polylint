//! SARIF 2.1.0 output for lint runs (`poly lint --format sarif`).
//!
//! One log with one run. Paths are relative `uri` values with no `originalUriBaseIds`, so the
//! bytes do not depend on the machine; results, rules and notifications are sorted, so they do not
//! depend on the order the runner produced them in. The writer follows GitHub's documented
//! requirements for code scanning (`$schema`, `tool.driver.name`, `message.text`, a relative
//! location with a start line) and its limits on results and rules per run.
//!
//! Not yet emitted: `partialFingerprints`, `fixes`, `automationDetails` and a justification on
//! `suppressions`. Each waits on data the run does not carry yet.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::RenderError;
use crate::engine::{Diagnostic, Severity, Span};
use crate::runner::{DegradedTool, LintError, LintRun, SkippedFile, SuppressedDiagnostic, SuppressionReason};

#[cfg(test)]
mod tests;

const SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const VERSION: &str = "2.1.0";
const INFORMATION_URI: &str = "https://github.com/polylint/polylint";
const FORMAT_NAME: &str = "sarif";

/// What the writer needs besides the run.
pub struct SarifContext<'a> {
    /// The poly version reported as `tool.driver.version`.
    pub tool_version: &'a str,
    /// The directory a path is made relative to when it is absolute.
    pub root: &'a Path,
    /// Whether the run verified everything it was asked to (`invocations[0].executionSuccessful`).
    pub execution_successful: bool,
}

/// How many results and rules one run may carry.
///
/// GitHub code scanning rejects a run over its documented limits, so the writer keeps what fits
/// and says so in a notification instead of emitting a log that will not upload.
#[derive(Debug, Clone, Copy)]
struct Limits {
    results: usize,
    rules: usize,
}

impl Limits {
    /// The limits in "SARIF support for code scanning": 25,000 results and 20,000 rules per run.
    const GITHUB: Self = Self {
        results: 25_000,
        rules: 20_000,
    };
}

/// Render a lint run as one SARIF 2.1.0 log.
///
/// # Errors
///
/// When the log cannot be serialized.
pub fn report_lint_sarif_run(run: &LintRun, context: &SarifContext<'_>) -> Result<String, RenderError> {
    render(run, context, &Limits::GITHUB)
}

fn render(run: &LintRun, context: &SarifContext<'_>, limits: &Limits) -> Result<String, RenderError> {
    let (results, rules, truncation) = select(candidates(run, context.root), limits);
    let mut notifications = notifications(run, context.root);
    notifications.extend(truncation);

    let mut invocation = Map::new();
    invocation.insert("executionSuccessful".into(), json!(context.execution_successful));
    if !notifications.is_empty() {
        invocation.insert("toolExecutionNotifications".into(), Value::Array(notifications));
    }
    let log = json!({
        "$schema": SCHEMA_URI,
        "version": VERSION,
        "runs": [{
            "tool": { "driver": {
                "name": "poly",
                "version": context.tool_version,
                "informationUri": INFORMATION_URI,
                "rules": rules.into_values().map(Rule::into_json).collect::<Vec<_>>(),
            }},
            "columnKind": "unicodeCodePoints",
            "invocations": [Value::Object(invocation)],
            "results": results,
        }],
    });
    serde_json::to_string_pretty(&log).map_err(|error| RenderError::new(FORMAT_NAME, error))
}

/// One finding, before it is assigned its rule index.
struct Candidate {
    rule_id: String,
    severity: Severity,
    help_uri: Option<String>,
    uri: String,
    span: Option<Span>,
    message: String,
    properties: Map<String, Value>,
    suppression: Option<&'static str>,
}

impl Candidate {
    fn from_diagnostic(uri: String, diagnostic: &Diagnostic) -> Self {
        let mut properties = Map::new();
        properties.insert("engine".into(), json!(diagnostic.engine));
        properties.insert("severity".into(), json!(severity_name(diagnostic.severity)));
        if let Some(description) = &diagnostic.description {
            properties.insert("description".into(), json!(description));
        }
        if !diagnostic.metadata.is_empty() {
            properties.insert("metadata".into(), json!(diagnostic.metadata));
        }
        Self {
            rule_id: rule_id(&diagnostic.engine, diagnostic.code.as_deref()),
            severity: diagnostic.severity,
            help_uri: diagnostic.url.clone(),
            uri,
            span: diagnostic.span,
            message: diagnostic.title.clone(),
            properties,
            suppression: None,
        }
    }

    fn from_suppressed(uri: String, suppressed: &SuppressedDiagnostic) -> Self {
        let mut properties = Map::new();
        properties.insert("engine".into(), json!(suppressed.engine));
        properties.insert("severity".into(), json!(severity_name(suppressed.severity)));
        Self {
            rule_id: rule_id(&suppressed.engine, suppressed.code.as_deref()),
            severity: suppressed.severity,
            help_uri: None,
            uri,
            span: suppressed.span,
            message: suppressed.title.clone(),
            properties,
            suppression: Some(match suppressed.reason {
                SuppressionReason::InlineSuppression => "inSource",
                SuppressionReason::PerFileIgnore | SuppressionReason::DefaultPathExclusion => "external",
            }),
        }
    }

    /// Findings first by severity, then by position: the order the limits drop from the end of.
    fn priority(&self) -> (bool, u8, &str, u32, u32, &str, &str) {
        let (line, column) = self.span.map_or((1, 1), |span| (span.start_line, span.start_col));
        (
            self.suppression.is_some(),
            severity_rank(self.severity),
            &self.uri,
            line,
            column,
            &self.rule_id,
            &self.message,
        )
    }

    fn into_json(self, rule_index: usize) -> Value {
        let mut entry = Map::new();
        entry.insert("ruleId".into(), json!(self.rule_id));
        entry.insert("ruleIndex".into(), json!(rule_index));
        entry.insert("level".into(), json!(level(self.severity)));
        entry.insert("message".into(), json!({ "text": self.message }));
        entry.insert(
            "locations".into(),
            json!([{ "physicalLocation": {
                "artifactLocation": { "uri": self.uri },
                "region": region(self.span),
            }}]),
        );
        entry.insert("properties".into(), Value::Object(self.properties));
        if let Some(kind) = self.suppression {
            entry.insert("suppressions".into(), json!([{ "kind": kind }]));
        }
        Value::Object(entry)
    }
}

/// A rule of `tool.driver.rules`, accumulated over every finding that names it.
struct Rule {
    id: String,
    severity: Severity,
    help_uri: Option<String>,
}

impl Rule {
    fn into_json(self) -> Value {
        let mut rule = Map::new();
        rule.insert("id".into(), json!(self.id));
        if let Some(uri) = self.help_uri {
            rule.insert("helpUri".into(), json!(uri));
        }
        rule.insert("defaultConfiguration".into(), json!({ "level": level(self.severity) }));
        rule.insert("properties".into(), json!({ "severity": severity_name(self.severity) }));
        Value::Object(rule)
    }
}

/// Every finding of the run, suppressed ones included, in `priority` order.
fn candidates(run: &LintRun, root: &Path) -> Vec<Candidate> {
    let found = run.results.iter().flat_map(|result| {
        let uri = uri(&result.path, root);
        result
            .diagnostics
            .iter()
            .map(move |diagnostic| Candidate::from_diagnostic(uri.clone(), diagnostic))
    });
    let dropped = run
        .suppressed
        .iter()
        .map(|suppressed| Candidate::from_suppressed(uri(&suppressed.path, root), suppressed));
    let mut all: Vec<Candidate> = found.chain(dropped).collect();
    all.sort_by(|a, b| a.priority().cmp(&b.priority()));
    all
}

/// Keep the findings that fit the limits and build the rule table from the kept ones.
///
/// `all` is in priority order, so what is dropped is the least severe, then the last by path and
/// position; a finding of a rule that would exceed the rule limit is dropped like the rest.
fn select(all: Vec<Candidate>, limits: &Limits) -> (Vec<Value>, BTreeMap<String, Rule>, Option<Value>) {
    let total = all.len();
    let mut kept: Vec<Candidate> = Vec::new();
    let mut rules: BTreeMap<String, Rule> = BTreeMap::new();
    for candidate in all {
        if kept.len() >= limits.results {
            break;
        }
        if !rules.contains_key(&candidate.rule_id) && rules.len() >= limits.rules {
            continue;
        }
        let rule = rules.entry(candidate.rule_id.clone()).or_insert_with(|| Rule {
            id: candidate.rule_id.clone(),
            severity: candidate.severity,
            help_uri: None,
        });
        if severity_rank(candidate.severity) < severity_rank(rule.severity) {
            rule.severity = candidate.severity;
        }
        if rule.help_uri.is_none() {
            rule.help_uri.clone_from(&candidate.help_uri);
        }
        kept.push(candidate);
    }
    let truncation = (kept.len() < total).then(|| {
        notification(
            "warning",
            &format!(
                "SARIF output truncated: kept {} of {total} results (limit {} results, {} rules)",
                kept.len(),
                limits.results,
                limits.rules
            ),
            None,
        )
    });
    let indices: BTreeMap<&str, usize> = rules
        .keys()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let results = kept
        .into_iter()
        .map(|candidate| {
            let index = indices[candidate.rule_id.as_str()];
            candidate.into_json(index)
        })
        .collect();
    (results, rules, truncation)
}

/// Run errors, skipped files and degraded tools, as the invocation's notifications.
fn notifications(run: &LintRun, root: &Path) -> Vec<Value> {
    let mut errors: Vec<&LintError> = run.errors.iter().collect();
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    let mut skipped: Vec<&SkippedFile> = run.skipped.iter().collect();
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    let mut degraded: Vec<&DegradedTool> = run.degraded.iter().collect();
    degraded.sort_by(|a, b| (&a.tool, a.language.id()).cmp(&(&b.tool, b.language.id())));

    let errors = errors.into_iter().map(|error| {
        let uri = uri(&error.path, root);
        notification("error", &format!("{uri}: {}", error.message), Some(&uri))
    });
    let skipped = skipped.into_iter().map(|skip| {
        let uri = uri(&skip.path, root);
        notification("note", &format!("skipped {uri}: {}", skip.reason), Some(&uri))
    });
    let degraded = degraded.into_iter().map(|tool| {
        let count = tool.files.len();
        let plural = if count == 1 { "was" } else { "were" };
        let noun = if count == 1 { "file" } else { "files" };
        notification(
            "warning",
            &format!(
                "{} {}: {count} {} {noun} {plural} handled without it",
                tool.tool,
                tool.reason,
                tool.language.id()
            ),
            None,
        )
    });
    errors.chain(skipped).chain(degraded).collect()
}

fn notification(level: &str, text: &str, uri: Option<&str>) -> Value {
    let mut entry = Map::new();
    entry.insert("level".into(), json!(level));
    entry.insert("message".into(), json!({ "text": text }));
    if let Some(uri) = uri {
        entry.insert(
            "locations".into(),
            json!([{ "physicalLocation": { "artifactLocation": { "uri": uri } } }]),
        );
    }
    Value::Object(entry)
}

/// The rule id of a finding: the engine and its code, or `<engine>/unknown` without a code.
fn rule_id(engine: &str, code: Option<&str>) -> String {
    match code {
        Some(code) => format!("{engine}:{code}"),
        None => format!("{engine}/unknown"),
    }
}

/// A SARIF `region`. A finding without a span starts on line 1; positions are never below 1.
fn region(span: Option<Span>) -> Value {
    match span {
        None => json!({ "startLine": 1 }),
        Some(span) => json!({
            "startLine": span.start_line.max(1),
            "startColumn": span.start_col.max(1),
            "endLine": span.end_line.max(span.start_line).max(1),
            "endColumn": span.end_col.max(1),
        }),
    }
}

const fn level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info | Severity::Hint => "note",
    }
}

const fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "hint",
    }
}

/// Lower is more severe.
const fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
        Severity::Hint => 3,
    }
}

/// A path as a relative, forward-slashed, percent-encoded URI reference.
fn uri(path: &Path, root: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let segments: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(segment) => Some(encode(&segment.to_string_lossy())),
            std::path::Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect();
    segments.join("/")
}

/// Percent-encode everything outside RFC 3986's unreserved set.
fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
