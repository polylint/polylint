//! The published JSON Schemas of the lint and format documents (ADR 0086).
//!
//! The schemas are committed under `schemas/` and embedded with `include_str!`, so the binary
//! prints them without `schemars` in the build and without network access, identically in every
//! build flavour. A test (behind the `schemars` feature) regenerates them from the document types
//! and fails when a committed file is stale.

use serde_json::Value;

/// The version of the lint and format document shapes. Additive changes keep it; a removed or
/// retyped field bumps it and adds a new `schemas/*.v<N>.schema.json` pair.
pub const SCHEMA_VERSION: u32 = 1;

/// The version of the `poly` build, stamped into every document.
pub const POLY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The committed schema of [`LintDocument`](super::LintDocument), as published.
pub const LINT_DOCUMENT_SCHEMA: &str = include_str!("../../../../schemas/lint-document.v1.schema.json");

/// The committed schema of [`FormatDocument`](super::FormatDocument), as published.
pub const FORMAT_DOCUMENT_SCHEMA: &str = include_str!("../../../../schemas/format-document.v1.schema.json");

/// The committed lint document schema, parsed.
///
/// # Panics
///
/// Never in a tested build: a test parses the embedded text.
#[must_use]
pub fn lint_document_schema() -> Value {
    parse(LINT_DOCUMENT_SCHEMA)
}

/// The committed format document schema, parsed.
///
/// # Panics
///
/// Never in a tested build: a test parses the embedded text.
#[must_use]
pub fn format_document_schema() -> Value {
    parse(FORMAT_DOCUMENT_SCHEMA)
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("the committed document schema is JSON")
}

/// The draft 2020-12 root schema of what `T` serializes to, the source the committed files are
/// checked against. Generated for serialization, so a field the document omits when empty
/// (`skip_serializing_if`) is not required.
#[cfg(feature = "schemars")]
#[must_use]
pub fn generated_schema<T: schemars::JsonSchema>() -> Value {
    let schema = schemars::generate::SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>();
    serde_json::to_value(schema).expect("a schema serializes")
}
