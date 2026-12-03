//! Conversions between the engine report types and the component wire DTOs.
//!
//! The wire types carry every field explicitly (no `skip_serializing_if`), so a round trip through
//! [`WireDiagnostic`] is lossless. The one field elided is a diagnostic's engine id when it is the
//! engine the request named ([`wire_diagnostic`] / [`diagnostic_from_wire`] take that name).

mod config;

use poly_component_protocol::{WireApplicability, WireDiagnostic, WireEdit, WireFix, WireSeverity, WireSpan};

pub use config::{engine_config_from_wire, engine_config_to_wire};

use crate::engine::{Applicability, Diagnostic, Edit, Fix, Severity, Span};

impl From<Severity> for WireSeverity {
    fn from(severity: Severity) -> Self {
        match severity {
            Severity::Error => WireSeverity::Error,
            Severity::Warning => WireSeverity::Warning,
            Severity::Info => WireSeverity::Info,
            Severity::Hint => WireSeverity::Hint,
        }
    }
}

impl From<WireSeverity> for Severity {
    fn from(severity: WireSeverity) -> Self {
        match severity {
            WireSeverity::Error => Severity::Error,
            WireSeverity::Warning => Severity::Warning,
            WireSeverity::Info => Severity::Info,
            WireSeverity::Hint => Severity::Hint,
        }
    }
}

impl From<Span> for WireSpan {
    fn from(span: Span) -> Self {
        WireSpan {
            start_line: span.start_line,
            start_col: span.start_col,
            end_line: span.end_line,
            end_col: span.end_col,
        }
    }
}

impl From<WireSpan> for Span {
    fn from(span: WireSpan) -> Self {
        Span {
            start_line: span.start_line,
            start_col: span.start_col,
            end_line: span.end_line,
            end_col: span.end_col,
        }
    }
}

impl From<&Edit> for WireEdit {
    fn from(edit: &Edit) -> Self {
        WireEdit {
            start_byte: edit.start_byte as u64,
            end_byte: edit.end_byte as u64,
            replacement: edit.replacement.clone(),
        }
    }
}

impl From<Applicability> for WireApplicability {
    fn from(applicability: Applicability) -> Self {
        match applicability {
            Applicability::Unsafe => WireApplicability::Unsafe,
            Applicability::Suggestion => WireApplicability::Suggestion,
            _ => WireApplicability::Safe,
        }
    }
}

impl From<WireApplicability> for Applicability {
    fn from(applicability: WireApplicability) -> Self {
        match applicability {
            WireApplicability::Safe => Applicability::Safe,
            WireApplicability::Unsafe => Applicability::Unsafe,
            WireApplicability::Suggestion => Applicability::Suggestion,
        }
    }
}

impl From<&Fix> for WireFix {
    fn from(fix: &Fix) -> Self {
        WireFix {
            applicability: fix.applicability.into(),
            description: fix.description.clone(),
            edits: fix.edits.iter().map(WireEdit::from).collect(),
        }
    }
}

impl TryFrom<WireFix> for Fix {
    type Error = OffsetOutOfRange;

    fn try_from(fix: WireFix) -> Result<Self, Self::Error> {
        let edits = fix.edits.into_iter().map(Edit::try_from).collect::<Result<_, _>>()?;
        Ok(Fix::new(fix.applicability.into(), edits).with_description(fix.description))
    }
}

/// A wire offset that does not fit this platform's `usize` (a 32-bit host given a >4 GiB offset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffsetOutOfRange(pub u64);

impl std::fmt::Display for OffsetOutOfRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "byte offset {} does not fit in usize", self.0)
    }
}

impl std::error::Error for OffsetOutOfRange {}

impl TryFrom<WireEdit> for Edit {
    type Error = OffsetOutOfRange;

    fn try_from(edit: WireEdit) -> Result<Self, Self::Error> {
        let offset = |v: u64| usize::try_from(v).map_err(|_| OffsetOutOfRange(v));
        Ok(Edit::new(
            offset(edit.start_byte)?,
            offset(edit.end_byte)?,
            edit.replacement,
        ))
    }
}

/// `d` as a finding of a reply to a request naming `engine`: its engine id travels only when it
/// differs from `engine`.
#[must_use]
pub fn wire_diagnostic(d: &Diagnostic, engine: &str) -> WireDiagnostic {
    WireDiagnostic {
        engine: (d.engine != engine).then(|| d.engine.clone()),
        code: d.code.clone(),
        severity: d.severity.into(),
        title: d.title.clone(),
        description: d.description.clone(),
        span: d.span.map(Into::into),
        url: d.url.clone(),
        fix: d.fix.iter().map(WireEdit::from).collect(),
        metadata: d.metadata.clone(),
        rule_id: d.rule_id.clone(),
        fingerprint: d.fingerprint.clone(),
        fixes: d.fixes.iter().map(WireFix::from).collect(),
    }
}

/// A finding of a reply to a request naming `engine`, back as a [`Diagnostic`]; the inverse of
/// [`wire_diagnostic`].
///
/// # Errors
///
/// [`OffsetOutOfRange`] when a fix offset does not fit this platform's `usize`.
pub fn diagnostic_from_wire(d: WireDiagnostic, engine: &str) -> Result<Diagnostic, OffsetOutOfRange> {
    let edits: Vec<Edit> = d.fix.into_iter().map(Edit::try_from).collect::<Result<_, _>>()?;
    let fixes: Vec<Fix> = d.fixes.into_iter().map(Fix::try_from).collect::<Result<_, _>>()?;
    let diagnostic = Diagnostic::new(
        d.engine.unwrap_or_else(|| engine.to_owned()),
        d.severity.into(),
        d.title,
    )
    .with_code(d.code)
    .with_description(d.description)
    .with_span(d.span.map(Into::into))
    .with_url(d.url)
    .with_rule_id(d.rule_id)
    .with_fingerprint(d.fingerprint)
    .with_metadata(d.metadata);
    // A component that sends no `fixes` offers `fix` as its one safe fix.
    if fixes.is_empty() {
        return Ok(diagnostic.with_fix(edits));
    }
    let mut diagnostic = diagnostic.with_fixes(fixes);
    // An engine may send an empty legacy `fix` beside a safe entry in `fixes`. Keep the alias
    // `with_fixes` derived from that safe entry instead of clearing it with the empty field.
    if !edits.is_empty() {
        diagnostic.fix = edits;
    }
    Ok(diagnostic)
}
