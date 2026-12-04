//! The data types a backend receives and produces — the file it is given, what it declares it can
//! do, and the findings and formatted output it returns.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::Fix;
use crate::language::Language;

/// A single file to be linted or formatted.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Path to the file on disk.
    pub path: PathBuf,
    /// Detected language of the file.
    pub language: Language,
    /// Full file contents. Held as `Arc<str>` so a single file's bytes can be
    /// shared across every engine that runs on it (and across fix passes)
    /// without re-cloning the contents on the per-file hot path.
    pub content: Arc<str>,
}

/// What a backend is able to do for its language(s).
#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    /// The backend can report diagnostics.
    pub lint: bool,
    /// The backend can reformat source.
    pub format: bool,
    /// The backend can produce autofixes for its diagnostics.
    pub fix: bool,
    /// The backend implements [`ProjectAnalysis::project_check`](crate::engine::ProjectAnalysis::project_check):
    /// analysis that needs the whole project (tree-wide ADR numbering, Python type checking) rather
    /// than one file at a time.
    pub project: bool,
}

/// Which operations a backend can perform over a whole batch in one call.
///
/// Batching exists for one reason: a backend whose per-file cost is dominated
/// by **process startup**. Measured on the development host, `shfmt` spends
/// ~17 ms of its ~18 ms per-file time starting the Go runtime, and the JVM
/// tools are an order of magnitude worse again — so amortizing one spawn across
/// many files is most of the available win. It buys nothing for an in-process
/// engine, which is why this defaults to off and every tier-1 backend leaves it
/// there.
///
/// `lint` exists for `shellcheck` alone, the one lint backend worth batching. It
/// batches by reproducing the stdin invocation rather than by handing the tool
/// real paths, which would change *what it reports* (`source` directives start
/// resolving). See ADR 0033 §6.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchSupport {
    /// The backend implements [`Batching::format_batch`](crate::engine::Batching::format_batch).
    pub format: bool,
    /// The backend implements [`Batching::lint_batch`](crate::engine::Batching::lint_batch).
    pub lint: bool,
}

/// Severity of a [`Diagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// A problem that should fail the run.
    Error,
    /// A likely problem that does not fail the run by default.
    Warning,
    /// Informational note.
    Info,
    /// A low-priority suggestion.
    Hint,
}

/// 1-based line/column source span.
///
/// Unlike [`Edit`] and [`Diagnostic`], `Span` is deliberately **not** `#[non_exhaustive]`: it is
/// `Copy`, its four coordinates fully describe a range, and it is not expected to gain a field, so
/// building it with a struct literal stays supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Span {
    /// 1-based line of the span start.
    pub start_line: u32,
    /// 1-based column of the span start.
    pub start_col: u32,
    /// 1-based line of the span end.
    pub end_line: u32,
    /// 1-based column of the span end.
    pub end_col: u32,
}

/// A byte-range replacement used to apply an autofix.
///
/// `#[non_exhaustive]`: build it with [`Edit::new`], so a field added later is not a breaking
/// change. Outside this crate a struct literal does not compile:
///
/// ```compile_fail,E0639
/// use poly_engine_api::engine::Edit;
///
/// let _ = Edit { start_byte: 0, end_byte: 1, replacement: String::new() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Edit {
    /// Inclusive start byte offset into the source.
    pub start_byte: usize,
    /// Exclusive end byte offset into the source.
    pub end_byte: usize,
    /// Text to substitute for the byte range.
    pub replacement: String,
}

impl Edit {
    /// Replace the bytes `start_byte..end_byte` of the source with `replacement`.
    pub fn new(start_byte: usize, end_byte: usize, replacement: impl Into<String>) -> Self {
        Self {
            start_byte,
            end_byte,
            replacement: replacement.into(),
        }
    }
}

/// How a finding relates to the baseline file a run was classified against (ADR 0108).
///
/// Set by the caller that loaded the baseline, never by an engine; absent from a run that named no
/// baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BaselineState {
    /// The run found this finding and the baseline does not record it.
    New,
    /// The baseline records this finding, so it was there when the baseline was written.
    Existing,
}

/// A normalized lint finding, uniform across all backends.
///
/// `#[non_exhaustive]`: build it with [`Diagnostic::new`] and the chained setters, so a field added
/// later is not a breaking change. Outside this crate a struct literal does not compile:
///
/// ```compile_fail,E0639
/// use poly_engine_api::engine::{Diagnostic, Severity};
///
/// let _ = Diagnostic {
///     engine: String::new(),
///     code: None,
///     severity: Severity::Error,
///     title: String::new(),
///     description: None,
///     span: None,
///     url: None,
///     fix: Vec::new(),
///     fixes: Vec::new(),
///     metadata: Default::default(),
/// };
/// ```
///
/// The constructor and setters build it:
///
/// ```
/// use poly_engine_api::engine::{Diagnostic, Edit, Severity, Span};
///
/// let diagnostic = Diagnostic::new("ruff", Severity::Warning, "unused import")
///     .with_code("F401".to_owned())
///     .with_span(Span { start_line: 1, start_col: 1, end_line: 1, end_col: 10 })
///     .with_fix(vec![Edit::new(0, 9, "")]);
/// assert_eq!(diagnostic.code.as_deref(), Some("F401"));
/// assert_eq!(diagnostic.fix.len(), 1);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Diagnostic {
    /// Id of the backend that produced this finding.
    pub engine: String,
    /// Tool-specific rule code, if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub code: Option<String>,
    /// Severity of the finding.
    pub severity: Severity,
    /// Short, one-line title — always shown (default view).
    pub title: String,
    /// Longer explanation if the tool provides one; shown only under --verbose.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    /// Source location, if known.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub span: Option<Span>,
    /// Rule/doc URL if the tool exposes one; shown only under --verbose.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub url: Option<String>,
    /// The edits `--fix` applies, applied atomically: either all edits apply, or none do (see
    /// `runner::apply_edits`).
    ///
    /// An alias for the edits of the first [`Applicability::Safe`](crate::engine::Applicability::Safe) entry
    /// of [`fixes`](Self::fixes); an engine whose own `unsafe_fixes` option is on also offers an unsafe
    /// fix here (see [`Diagnostic::offer_unsafe_fix`]). Deprecated for the 0.x series: read `fixes`.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub fix: Vec<Edit>,
    /// Every fix the engine has for this finding, with its applicability. The fixes are
    /// alternatives: at most one is applied (see [`Diagnostic::applicable_edits`]).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub fixes: Vec<Fix>,
    /// Tool-specific extras (rule URL, fix applicability, category, …), rendered
    /// verbatim by the output layer. Empty for most findings.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: std::collections::BTreeMap<String, String>,
    /// Stable id of the rule: `<engine>/<code>`, or `<engine>:<language>/<code>` when the engine
    /// name is registered for more than one language (`<engine>/unknown` without a code). The
    /// runner fills it in when the engine leaves it empty, so every reported finding has one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rule_id: Option<String>,
    /// Identity of the finding across runs (`poly1:<hex>`): stable when the finding moves to
    /// another line, different when its line text changes. Set by the runner, never by an engine
    /// (ADR 0087).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fingerprint: Option<String>,
    /// How this finding relates to the baseline a run was classified against (ADR 0108). Absent
    /// unless the run named one, so a run without a baseline serializes exactly as before.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub baseline: Option<BaselineState>,
}

impl Diagnostic {
    /// A finding from `engine` with the given `severity` and one-line `title`; every optional
    /// field starts empty.
    pub fn new(engine: impl Into<String>, severity: Severity, title: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
            code: None,
            severity,
            title: title.into(),
            description: None,
            span: None,
            url: None,
            fix: Vec::new(),
            fixes: Vec::new(),
            metadata: std::collections::BTreeMap::new(),
            rule_id: None,
            fingerprint: None,
            baseline: None,
        }
    }

    /// Set the tool-specific rule code; `None` leaves the finding code-less.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<Option<String>>) -> Self {
        self.code = code.into();
        self
    }

    /// Set the longer explanation shown under `--verbose`.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<Option<String>>) -> Self {
        self.description = description.into();
        self
    }

    /// Set the source location.
    #[must_use]
    pub fn with_span(mut self, span: impl Into<Option<Span>>) -> Self {
        self.span = span.into();
        self
    }

    /// Set the rule/doc URL shown under `--verbose`.
    #[must_use]
    pub fn with_url(mut self, url: impl Into<Option<String>>) -> Self {
        self.url = url.into();
        self
    }

    /// Set the suggested autofix, applied atomically (see [`Diagnostic::fix`]).
    #[must_use]
    pub fn with_fix(mut self, fix: Vec<Edit>) -> Self {
        // The alias and the list are one answer: a caller setting `fix` means one safe fix.
        self.set_fix(fix);
        self
    }

    /// Set the stable rule id, for an engine that names its rules itself; the runner derives it
    /// from `engine` and `code` when it is left empty.
    #[must_use]
    pub fn with_rule_id(mut self, rule_id: impl Into<Option<String>>) -> Self {
        self.rule_id = rule_id.into();
        self
    }

    /// Set the fingerprint. The runner overwrites it, so only a producer outside a run needs this.
    #[must_use]
    pub fn with_fingerprint(mut self, fingerprint: impl Into<Option<String>>) -> Self {
        self.fingerprint = fingerprint.into();
        self
    }

    /// Set the tool-specific extras.
    #[must_use]
    pub fn with_metadata(mut self, metadata: std::collections::BTreeMap<String, String>) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Result of a format pass.
#[derive(Debug, Clone)]
pub enum FormatOutput {
    /// The input was already formatted.
    Unchanged,
    /// The formatted source (differs from the input).
    Formatted(String),
}
