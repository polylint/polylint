//! The grammar half of `poly components status`, `sync` and `import` (ADR 0159).
//!
//! Grammars are native libraries the generic tier loads, downloaded by `tree-sitter-language-pack`
//! and verified against the digests this release embeds. These functions only adapt `poly-grammar`
//! to the command's documents.

use std::path::Path;

use anyhow::Context;
use poly_grammar::{GrammarState, GrammarStatus};
use serde::Serialize;

use super::ops::Actions;

/// One grammar in a status document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrammarRow {
    /// The grammar name.
    pub name: String,
    /// `bundled`, `installed`, `missing`, `untrusted`, `failed` or `unknown`.
    pub state: &'static str,
    /// Why it is untrusted or failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Whether a run can load it.
    pub usable: bool,
}

impl From<GrammarStatus> for GrammarRow {
    fn from(status: GrammarStatus) -> Self {
        Self {
            name: status.name,
            state: status.state.label(),
            detail: status.state.detail().map(str::to_owned),
            usable: status.state.usable(),
        }
    }
}

/// Where each of `names` stands. Never downloads.
#[must_use]
pub fn status(names: &[String]) -> Vec<GrammarRow> {
    poly_grammar::status(names).into_iter().map(GrammarRow::from).collect()
}

/// Add one row to `actions` for each of `names`: downloaded when `offline` is false, only checked
/// when it is true (a grammar that is not there then fails, as a component does).
pub fn sync(actions: &mut Actions, names: &[String], offline: bool) {
    let before = poly_grammar::status(names);
    let after = poly_grammar::sync(names, offline);
    for (before, after) in before.iter().zip(&after) {
        let name = format!("grammar {}", after.name);
        match &after.state {
            GrammarState::Bundled => actions.push(&name, "bundled", None),
            GrammarState::Installed if before.state == GrammarState::Installed => {
                actions.push(&name, "already_installed", None);
            }
            GrammarState::Installed => actions.push(&name, "installed", None),
            GrammarState::Unknown => actions.push(&name, "skipped", Some("the pack has no such grammar".into())),
            GrammarState::Missing => actions.push(&name, "failed", Some("not downloaded and poly is offline".into())),
            GrammarState::Untrusted(reason) | GrammarState::Failed(reason) => {
                actions.push(&name, "failed", Some(reason.clone()));
            }
        }
    }
}

/// Install the grammar archive in `bytes`, read from `archive`.
///
/// # Errors
///
/// When the archive is not the one this release embeds for the host, or cannot be installed.
pub fn import(actions: &mut Actions, archive: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let imported =
        poly_grammar::import_archive(bytes).with_context(|| format!("{} was not installed", archive.display()))?;
    actions.push(
        &archive.file_name().map_or_else(
            || archive.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        "imported",
        Some(format!(
            "{} grammar libraries for {}",
            imported.libraries, imported.platform
        )),
    );
    Ok(())
}
