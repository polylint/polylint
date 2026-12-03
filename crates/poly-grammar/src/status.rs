//! Where each grammar a run needs stands: what `poly components status` and `sync` report for
//! grammars (ADR 0098).

use crate::gate::{GateError, ensure_trusted};

/// Where one grammar stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrammarState {
    /// The pack has no grammar of this name.
    Unknown,
    /// Compiled into the binary: nothing to download or verify.
    Bundled,
    /// Downloaded, and the cache is the one this release embeds the digest of.
    Installed,
    /// Not downloaded.
    Missing,
    /// Downloaded, but the cache records something other than what this release embeds, or
    /// nothing verifiable.
    Untrusted(String),
    /// A download was attempted and failed.
    Failed(String),
}

impl GrammarState {
    /// Whether a run can load the grammar.
    #[must_use]
    pub fn usable(&self) -> bool {
        matches!(self, Self::Bundled | Self::Installed)
    }

    /// The word reports use.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Bundled => "bundled",
            Self::Installed => "installed",
            Self::Missing => "missing",
            Self::Untrusted(_) => "untrusted",
            Self::Failed(_) => "failed",
        }
    }

    /// Why the grammar is not usable, when there is a reason to give.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Untrusted(reason) | Self::Failed(reason) => Some(reason),
            _ => None,
        }
    }
}

/// One grammar and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrammarStatus {
    /// The grammar name.
    pub name: String,
    /// Where it stands.
    pub state: GrammarState,
}

/// Where each of `names` stands. Never downloads.
#[must_use]
pub fn status(names: &[String]) -> Vec<GrammarStatus> {
    let downloaded = tree_sitter_language_pack::downloaded_languages();
    names
        .iter()
        .map(|name| GrammarStatus {
            name: name.clone(),
            state: inspect(name, &downloaded),
        })
        .collect()
}

/// Make each of `names` usable. Online, downloads the ones that are missing, after the cache
/// passes the gate; offline, only reports where they stand (`offline` mirrors `--offline`).
#[must_use]
pub fn sync(names: &[String], offline: bool) -> Vec<GrammarStatus> {
    let failure = (!offline).then(|| fetch_missing(names)).and_then(Result::err);
    status(names)
        .into_iter()
        .map(|mut entry| {
            if let (GrammarState::Missing, Some(reason)) = (&entry.state, &failure) {
                entry.state = GrammarState::Failed(reason.clone());
            }
            entry
        })
        .collect()
}

fn fetch_missing(names: &[String]) -> Result<(), String> {
    let downloaded = tree_sitter_language_pack::downloaded_languages();
    // An online sync also verifies a cache that exists without its manifest or verification
    // marker: the gate fetches the missing metadata, which a read-only offline sync never does.
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| {
            matches!(
                inspect(name, &downloaded),
                GrammarState::Missing | GrammarState::Untrusted(_)
            )
        })
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    crate::prefetch(&missing).map_err(|error| error.to_string())
}

fn inspect(name: &str, downloaded: &[String]) -> GrammarState {
    if !tree_sitter_language_pack::has_language(name) {
        return GrammarState::Unknown;
    }
    if !tree_sitter_language_pack::has_parser(name) {
        return GrammarState::Missing;
    }
    if !downloaded.iter().any(|installed| installed == name) {
        return GrammarState::Bundled;
    }
    match ensure_trusted(false) {
        Ok(()) => GrammarState::Installed,
        Err(GateError::Untrusted(reason) | GateError::Unavailable(reason)) => GrammarState::Untrusted(reason),
    }
}

#[cfg(test)]
mod tests;
