//! What a run **dropped**, and which mechanism dropped it.
//!
//! poly's reporting surface follows one rule: *a limitation of poly is charged
//! to the coverage budget and names the limitation; an instruction from the
//! caller is never charged, and names itself.* Skips had the second half —
//! every skip carries a reason — and suppressions did not. Three mechanisms
//! removed diagnostics from a report with nothing anywhere saying so: a pack
//! rule's default path exclusions, a `[per-file-ignores]` glob match, and an
//! in-source `poly: allow[…]` directive.
//!
//! A [`SuppressedDiagnostic`] per dropped finding closes that. It is not a
//! coverage claim — every one of these is something the caller asked for, so
//! none is charged to `--deny-skips` — but it makes the ask auditable: the
//! unfiltered finding set is `results` plus `suppressed`, reconstructible from
//! a single run rather than by re-running poly with the filters switched off.
//!
//! An entry carries the finding itself, so it can be matched back to one
//! specific result, and the evidence of the ask: the reason an inline directive
//! gave and where it sits, or the glob a path rule matched (ADR 0090). A rule's
//! default path exclusions keep the compact `path` / `code` / `reason` form
//! unless the run asks for detail, because one entry per excluded finding is the
//! bulk of a large run's suppressions.

use std::path::PathBuf;

use serde::Serialize;

use crate::engine::{Diagnostic, Span};

/// Which mechanism dropped a diagnostic.
///
/// Kept as distinct variants rather than a free-text reason because the three
/// are fixed in a different place: a default path exclusion is edited in the
/// rule's own YAML (or overridden in `[per-file-ignores]`), a per-file ignore
/// in `poly.toml`, and an inline suppression in the source file itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SuppressionReason {
    /// A rule's own `ignores:` globs, declared in the rule YAML that defines
    /// it — poly's built-in ast-grep pack ships several. These are *defaults*:
    /// naming the rule in `[per-file-ignores]` replaces them outright.
    DefaultPathExclusion,
    /// A `[per-file-ignores]` entry in the resolved `poly.toml`.
    PerFileIgnore,
    /// An in-source `poly: allow[…]` / `poly: allow-file[…]` directive
    /// (ADR 0028).
    InlineSuppression,
}

/// What an entry says about the finding it dropped.
///
/// Serialized flat into the entry, untagged: [`Self::Detailed`] contributes the
/// diagnostic's own fields (`engine`, `code`, `severity`, `title`, `span`, ...),
/// [`Self::Summary`] only its `code`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum SuppressedFinding {
    /// The whole diagnostic the run found, as it would have appeared in `results`.
    Detailed(Diagnostic),
    /// Only the rule code is serialized — the compact form kept for default path
    /// exclusions. The rest of the finding stays in memory for renderers that need
    /// it (SARIF names the rule and places the span), but never reaches the document.
    Summary {
        /// The diagnostic's rule code, when it had one.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// The dropped finding behind the compact form. Never serialized.
        #[serde(skip)]
        source: Diagnostic,
    },
}

/// One diagnostic a run found and then dropped, and why.
///
/// The `code` is optional because a code-less diagnostic is suppressible too —
/// `poly: allow-file[*]` covers everything, including findings no engine gave
/// a rule id. Omitting the field rather than inventing a placeholder keeps the
/// entry honest: it still counts toward `results + suppressed`, and a reader
/// can see that poly had no rule name to report.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct SuppressedDiagnostic {
    /// File the dropped diagnostic was reported against.
    pub path: PathBuf,
    /// The dropped finding: whole, or reduced to its rule code.
    #[serde(flatten)]
    pub finding: SuppressedFinding,
    /// The mechanism that dropped it.
    pub reason: SuppressionReason,
    /// The reason text an inline directive gave. Only for
    /// [`SuppressionReason::InlineSuppression`]: a glob is not a reason, so path
    /// rules report [`Self::matched`] instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub justification: Option<String>,
    /// Where the `poly: allow[...]` comment is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directive_span: Option<Span>,
    /// The glob that matched, for a path-based mechanism.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
}

impl SuppressedDiagnostic {
    /// Record `diagnostic` as dropped from `path` by `reason`.
    pub fn new(path: &std::path::Path, diagnostic: &Diagnostic, reason: SuppressionReason) -> Self {
        Self {
            path: path.to_path_buf(),
            finding: SuppressedFinding::Detailed(diagnostic.clone()),
            reason,
            justification: None,
            directive_span: None,
            matched: None,
        }
    }

    /// Record the reason text and location of the directive that dropped it.
    pub(crate) fn with_directive(mut self, justification: &str, span: Span) -> Self {
        self.justification = Some(justification.to_owned());
        self.directive_span = Some(span);
        self
    }

    /// Record the glob that matched.
    pub(crate) fn with_matched(mut self, glob: &str) -> Self {
        self.matched = Some(glob.to_owned());
        self
    }

    /// The dropped diagnostic's rule code, when it had one.
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match &self.finding {
            SuppressedFinding::Detailed(diagnostic) => diagnostic.code.as_deref(),
            SuppressedFinding::Summary { code, .. } => code.as_deref(),
        }
    }

    /// The dropped diagnostic, unless this entry was reduced to its code.
    #[must_use]
    pub fn diagnostic(&self) -> Option<&Diagnostic> {
        match &self.finding {
            SuppressedFinding::Detailed(diagnostic) => Some(diagnostic),
            SuppressedFinding::Summary { .. } => None,
        }
    }

    /// The dropped finding behind the entry, whole or summarized.
    fn source(&self) -> &Diagnostic {
        match &self.finding {
            SuppressedFinding::Detailed(diagnostic) => diagnostic,
            SuppressedFinding::Summary { source, .. } => source,
        }
    }

    /// The id of the engine that produced the dropped finding.
    ///
    /// Read by the SARIF writer, which names the rule from the engine and the code; the JSON
    /// document carries the whole finding instead, except for a summarized path exclusion.
    #[must_use]
    pub fn engine(&self) -> &str {
        &self.source().engine
    }

    /// The dropped finding's severity.
    #[must_use]
    pub fn severity(&self) -> crate::engine::Severity {
        self.source().severity
    }

    /// The dropped finding's title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.source().title
    }

    /// The dropped finding's span, when it had one.
    #[must_use]
    pub fn span(&self) -> Option<Span> {
        self.source().span
    }

    /// Reduce a default path exclusion to the compact `path` / `code` / `reason` form; any
    /// other entry is kept whole.
    pub(crate) fn summarize_default_exclusion(&mut self) {
        if self.reason != SuppressionReason::DefaultPathExclusion {
            return;
        }
        if let SuppressedFinding::Summary { .. } = self.finding {
            return;
        }
        let code = self.code().map(str::to_owned);
        let source = self.source().clone();
        self.finding = SuppressedFinding::Summary { code, source };
        self.matched = None;
    }
}
