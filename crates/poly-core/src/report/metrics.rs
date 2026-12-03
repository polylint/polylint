//! The `poly metrics` document: every analysed file with its symbols' measurements (ADR 0093).
//!
//! Versioned and published like the lint document: a committed JSON Schema, embedded in the
//! binary, that a test holds the output to. Additive changes keep [`METRICS_SCHEMA_VERSION`]; a
//! removed or retyped field bumps it and adds a new `schemas/metrics-document.v<N>.schema.json`.

use serde::Serialize;
use serde_json::Value;

use crate::runner::{FileMetrics, LintError, MetricsRun, SkippedFile};

/// The version of the metrics document shape.
pub const METRICS_SCHEMA_VERSION: u32 = 1;

/// The version of the `poly` build, stamped into the document.
const POLY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The committed schema of [`MetricsDocument`], as published.
pub const METRICS_DOCUMENT_SCHEMA: &str = include_str!("../../../../schemas/metrics-document.v1.schema.json");

/// The committed metrics document schema, parsed.
///
/// # Panics
///
/// Never in a tested build: a test parses the embedded text.
#[must_use]
pub fn metrics_document_schema() -> Value {
    serde_json::from_str(METRICS_DOCUMENT_SCHEMA).expect("the committed metrics document schema is JSON")
}

/// What `poly metrics --format json` prints.
#[derive(Debug, Clone, Serialize)]
pub struct MetricsDocument {
    /// [`METRICS_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// The `poly` build that produced the document.
    pub poly_version: &'static str,
    /// Every analysed file, sorted by path.
    pub files: Vec<FileMetrics>,
    /// Files nothing was measured on, with the reason. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedFile>,
    /// Files that could not be read. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<LintError>,
}

impl From<MetricsRun> for MetricsDocument {
    fn from(run: MetricsRun) -> Self {
        Self {
            schema_version: METRICS_SCHEMA_VERSION,
            poly_version: POLY_VERSION,
            files: run.files,
            skipped: run.skipped,
            errors: run.errors,
        }
    }
}
