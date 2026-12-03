//! Printing the `poly fetch` document: pretty, JSON or TOON.

use super::plan::{Document, Kind};
use crate::OutputFormat;

/// Print `document` in `format`.
///
/// # Errors
///
/// When the document cannot be serialized.
pub fn emit(format: OutputFormat, document: &Document) -> anyhow::Result<()> {
    match format {
        OutputFormat::Pretty => print_pretty(document),
        OutputFormat::Json => println!("{}", poly_core::report::render_json(document)?),
        OutputFormat::Toon => println!("{}", poly_core::report::render_toon(document)?),
        // The caller rejects it before a fetch; keep the match total rather than defaulting it.
        OutputFormat::Sarif => anyhow::bail!("`--format sarif` is only supported by `poly lint`"),
    }
    Ok(())
}

fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Component => "component",
        Kind::Tool => "tool",
    }
}

fn print_pretty(document: &Document) {
    if document.artifacts.is_empty() && document.unresolved.is_empty() {
        println!("nothing to fetch");
    }
    for artifact in &document.artifacts {
        println!(
            "{:<9} {} {} ({})  sha256:{}\n          {}\n          -> {}",
            label(artifact.kind),
            artifact.name,
            artifact.version,
            artifact.platform,
            artifact.sha256,
            artifact.url,
            artifact.dest
        );
    }
    for entry in &document.unresolved {
        println!("unresolved {} {}: {}", label(entry.kind), entry.name, entry.reason);
    }
    for result in &document.results {
        match &result.detail {
            Some(detail) => println!("{:<9} {} {}  {detail}", result.action, label(result.kind), result.name),
            None => println!("{:<9} {} {}", result.action, label(result.kind), result.name),
        }
    }
}
