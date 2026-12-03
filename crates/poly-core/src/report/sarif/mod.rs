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

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value, json};

use super::RenderError;
use crate::engine::{Diagnostic, Severity, Span};
use crate::language::Language;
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
    /// A whole-project phase error the invocation must report. A phase that only found findings
    /// stays a finding; an error means the run did not finish what it was asked to do.
    pub phase_error: Option<&'a str>,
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
    /// The limits in "SARIF support for code scanning": 25,000 results and 25,000 rules per run.
    const GITHUB: Self = Self {
        results: 25_000,
        rules: 25_000,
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
    if let Some(error) = context.phase_error {
        notifications.push(notification(
            "error",
            &format!("whole-project lint phase failed: {error}"),
            None,
        ));
    }

    let mut invocation = Map::new();
    invocation.insert(
        "executionSuccessful".into(),
        json!(context.execution_successful && context.phase_error.is_none()),
    );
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
    /// The emitted properties as text, so two findings that agree on every other field still sort
    /// deterministically by description and metadata.
    sort_key: String,
    suppression: Option<&'static str>,
}

impl Candidate {
    fn from_diagnostic(uri: String, path: &Path, diagnostic: &Diagnostic) -> Self {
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
            rule_id: rule_id(
                &diagnostic.engine,
                diagnostic.code.as_deref(),
                rule_language(&diagnostic.engine, path).as_ref(),
            ),
            severity: diagnostic.severity,
            help_uri: absolute_help_uri(diagnostic.url.as_deref()),
            uri,
            span: diagnostic.span,
            message: diagnostic.title.clone(),
            sort_key: properties_text(&properties),
            properties,
            suppression: None,
        }
    }

    fn from_suppressed(uri: String, path: &Path, suppressed: &SuppressedDiagnostic) -> Self {
        let mut properties = Map::new();
        properties.insert("engine".into(), json!(suppressed.engine()));
        properties.insert("severity".into(), json!(severity_name(suppressed.severity())));
        Self {
            rule_id: rule_id(
                suppressed.engine(),
                suppressed.code(),
                rule_language(suppressed.engine(), path).as_ref(),
            ),
            severity: suppressed.severity(),
            help_uri: None,
            uri,
            span: suppressed.span(),
            message: suppressed.title().to_owned(),
            sort_key: properties_text(&properties),
            properties,
            suppression: Some(match suppressed.reason {
                SuppressionReason::InlineSuppression => "inSource",
                SuppressionReason::PerFileIgnore | SuppressionReason::DefaultPathExclusion => "external",
            }),
        }
    }

    /// Findings first by severity, then by position: the order the limits drop from the end of.
    fn priority(&self) -> (bool, u8, &str, u32, u32, &str, &str, &str) {
        let (line, column) = self.span.map_or((1, 1), |span| (span.start_line, span.start_col));
        (
            self.suppression.is_some(),
            severity_rank(self.severity),
            &self.uri,
            line,
            column,
            &self.rule_id,
            &self.message,
            &self.sort_key,
        )
    }

    fn into_json(self, rule_index: usize) -> Value {
        let mut entry = Map::new();
        entry.insert("ruleId".into(), json!(self.rule_id));
        entry.insert("ruleIndex".into(), json!(rule_index));
        entry.insert("level".into(), json!(level(self.severity)));
        entry.insert("message".into(), json!({ "text": message_text(&self.message) }));
        entry.insert(
            "locations".into(),
            json!([{ "physicalLocation": {
                "artifactLocation": { "uri": self.uri },
                "region": region(self.span),
            }}]),
        );
        entry.insert("properties".into(), Value::Object(self.properties));
        // SARIF treats an omitted `suppressions` as null and forbids mixing null and non-null in
        // one run, so an active finding carries the empty array rather than no key at all.
        entry.insert(
            "suppressions".into(),
            match self.suppression {
                Some(kind) => json!([{ "kind": kind }]),
                None => json!([]),
            },
        );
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
            .map(move |diagnostic| Candidate::from_diagnostic(uri.clone(), &result.path, diagnostic))
    });
    let dropped = run
        .suppressed
        .iter()
        .map(|suppressed| Candidate::from_suppressed(uri(&suppressed.path, root), &suppressed.path, suppressed));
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
    errors.sort_by_key(|error| (uri(&error.path, root), error.message.clone()));
    let mut skipped: Vec<&SkippedFile> = run.skipped.iter().collect();
    skipped.sort_by_key(|skip| (uri(&skip.path, root), skip.reason.clone()));
    let mut degraded: Vec<&DegradedTool> = run.degraded.iter().collect();
    degraded.sort_by_key(|tool| {
        (
            tool.tool.clone(),
            tool.language.id().to_owned(),
            tool.reason.clone(),
            tool.files.len(),
        )
    });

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
    entry.insert("message".into(), json!({ "text": message_text(text) }));
    if let Some(uri) = uri {
        entry.insert(
            "locations".into(),
            json!([{ "physicalLocation": { "artifactLocation": { "uri": uri } } }]),
        );
    }
    Value::Object(entry)
}

/// The rule id of a finding: the engine and its code, or `<engine>/unknown` without a code.
///
/// A cross-cutting engine can define the same rule id for several languages (two ast-grep rules
/// named `no-print`, one for Rust and one for Python). The file's language disambiguates them so
/// the rule table carries one descriptor and one help link per real rule.
fn rule_id(engine: &str, code: Option<&str>, language: Option<&Language>) -> String {
    let base = match code {
        Some(code) => format!("{engine}:{code}"),
        None => format!("{engine}/unknown"),
    };
    match language {
        Some(language) => format!("{base} ({})", language.id()),
        None => base,
    }
}

/// The language a cross-cutting rule ran for, derived from the file it reported on.
///
/// An ast-grep rule names the grammar it applies to, and only files of that language reach it, so
/// the path is enough to tell two same-named rules apart. Other engines key their rules by code
/// alone.
fn rule_language(engine: &str, path: &Path) -> Option<Language> {
    (engine == "astgrep").then(|| Language::from_path(path)).flatten()
}

/// A `helpUri` must be an absolute URI; a rule may carry a relative documentation path.
fn absolute_help_uri(url: Option<&str>) -> Option<String> {
    url.filter(|url| {
        let lower = url.to_ascii_lowercase();
        lower.starts_with("http://") || lower.starts_with("https://")
    })
    .map(str::to_owned)
}

/// The emitted properties as text, for a stable order between otherwise-equal findings.
fn properties_text(properties: &Map<String, Value>) -> String {
    serde_json::to_string(properties).unwrap_or_default()
}

/// SARIF reads `{n}` in `message.text` as an argument placeholder unless it has an `arguments`
/// array, so a literal brace must be doubled.
fn message_text(text: &str) -> String {
    if text.contains('{') || text.contains('}') {
        text.replace('{', "{{").replace('}', "}}")
    } else {
        text.to_owned()
    }
}

/// A SARIF `region`. A finding without a span starts on line 1; positions are never below 1.
fn region(span: Option<Span>) -> Value {
    match span {
        None => json!({ "startLine": 1 }),
        Some(span) => {
            let start_line = span.start_line.max(1);
            let start_column = span.start_col.max(1);
            let end_line = span.end_line.max(start_line);
            // A component can send an end column before the start column on the same line; a
            // region that ends before it starts is invalid.
            let end_column = if end_line == start_line {
                span.end_col.max(start_column)
            } else {
                span.end_col.max(1)
            };
            json!({
                "startLine": start_line,
                "startColumn": start_column,
                "endLine": end_line,
                "endColumn": end_column,
            })
        }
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
    let relative = relative_to_root(path, root);
    let segments: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(segment) => Some(encode_os(segment)),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect();
    segments.join("/")
}

/// `path` relative to `root`, spelled lexically.
///
/// `strip_prefix` succeeds only for a descendant, but the runner keeps an absolute path when a
/// file outside the checkout is named explicitly. Falling back to the raw path there would drop
/// its leading separator and turn `/work/other/a.py` into `work/other/a.py`, a different file
/// inside the checkout. Both absolute paths are compared component by component instead, and the
/// part of `root` the path is not under becomes `..` (`../other/a.py`). A relative path, or one
/// on another root such as a Windows drive, has no such spelling and is returned unchanged.
fn relative_to_root<'a>(path: &'a Path, root: &Path) -> Cow<'a, Path> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Cow::Borrowed(relative);
    }
    if !path.is_absolute() || !root.is_absolute() {
        return Cow::Borrowed(path);
    }
    let path_components: Vec<Component<'_>> = path.components().collect();
    let root_components: Vec<Component<'_>> = root.components().collect();
    let shared = path_components
        .iter()
        .zip(&root_components)
        .take_while(|(path, root)| path == root)
        .count();
    // Both paths are absolute, so a Unix pair always shares its root; on Windows a different
    // drive shares nothing and has no relative spelling.
    if shared == 0 {
        return Cow::Borrowed(path);
    }
    let mut relative = PathBuf::new();
    for _ in &root_components[shared..] {
        relative.push("..");
    }
    for component in &path_components[shared..] {
        relative.push(component.as_os_str());
    }
    Cow::Owned(relative)
}

/// Encode a path segment from its raw bytes, so two distinct names that are both invalid UTF-8 do
/// not collapse onto one URI through `to_string_lossy`.
#[cfg(unix)]
fn encode_os(segment: &std::ffi::OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    encode(segment.as_bytes())
}

#[cfg(not(unix))]
fn encode_os(segment: &std::ffi::OsStr) -> String {
    encode(segment.to_string_lossy().as_bytes())
}

/// Percent-encode everything outside RFC 3986's unreserved set.
fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
