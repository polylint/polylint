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
    let pack = crate::location::pack().ok();
    let downloaded = pack.map(|pack| pack.downloaded_languages()).unwrap_or_default();
    names
        .iter()
        .map(|name| GrammarStatus {
            name: name.clone(),
            state: inspect(name, &downloaded, pack),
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
    let pack = crate::location::pack().map_err(|error| error.to_string())?;
    let downloaded = pack.downloaded_languages();
    // An online sync also verifies a cache that exists without its manifest or verification
    // marker: the gate fetches the missing metadata, which a read-only offline sync never does.
    let missing: Vec<&str> = names
        .iter()
        .filter(|name| {
            matches!(
                inspect(name, &downloaded, Some(pack)),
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

fn inspect(name: &str, downloaded: &[String], pack: Option<&tree_sitter_language_pack::Pack>) -> GrammarState {
    let Some(pack) = pack else {
        return GrammarState::Unknown;
    };
    inspect_with(
        pack.has_language(name),
        downloaded.iter().any(|installed| installed == name),
        || pack.has_parser(name),
        || ensure_trusted(false),
    )
}

/// The state of a grammar from the two facts that need no load (`known`, `cached`) and two probes
/// called only when the decision reaches them.
///
/// `loadable` answers [`tree_sitter_language_pack::Pack::has_parser`], which loads the library it finds,
/// so `trust` must decide first: a cache this release cannot vouch for never reaches the loader.
fn inspect_with(
    known: bool,
    cached: bool,
    loadable: impl FnOnce() -> bool,
    trust: impl FnOnce() -> Result<(), GateError>,
) -> GrammarState {
    if !known {
        return GrammarState::Unknown;
    }
    if !cached {
        // Outside the download cache, `loadable` can only answer for a grammar compiled into the
        // binary or one in the build's own library directory; neither is the gate's to judge.
        return if loadable() {
            GrammarState::Bundled
        } else {
            GrammarState::Missing
        };
    }
    // The name has a library in the download cache, so it is the gate's to judge before anything
    // loads it. A refusal outranks a missing library: establishing that the cache holds no parser
    // would itself need the load the gate forbids.
    if let Err(GateError::Untrusted(reason) | GateError::Unavailable(reason)) = trust() {
        return GrammarState::Untrusted(reason);
    }
    if !loadable() {
        return GrammarState::Missing;
    }
    GrammarState::Installed
}

#[cfg(test)]
mod tests;
