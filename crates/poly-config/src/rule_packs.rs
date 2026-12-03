//! Rule-pack sources: ast-grep rule sets a host supplies from anywhere but a directory.
//!
//! The ast-grep engine has always read user rules from the directories named by
//! `[rules] dirs` (plus poly's embedded pack). A host that embeds polylint can
//! hold the same rules in another form — bundled into its binary, generated at
//! start-up, or produced by an editor buffer — and has no way to hand them over
//! except by writing temporary files and pointing `[rules] dirs` at them, which
//! loses the pack's identity in cache keys and in the report.
//!
//! [`RulePackSource`] is that seam. A source returns [`RulePack`] values, each
//! an id, the YAML documents it holds, and optional path-ignore globs; the run
//! carries the source in its [`RunContext`](crate::RunContext), and the ast-grep
//! engine layers the packs exactly like a directory pack: a source rule wins
//! over a built-in rule of the same id, `[per-file-ignores]` and in-source
//! suppression apply unchanged, and a rule's own `ignores:` globs are honoured
//! (ADR 0105).
//!
//! A source is host code, never `poly.toml`: the config cannot name a type to
//! construct. [`DirectoryRulePackSource`] is the provided implementation for a
//! host that already holds rule directories, and the default path — a run with
//! no source — is poly's own directory loading, unchanged.

use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A host-supplied source of ast-grep rule packs.
///
/// Called at most once per [`RunContext`](crate::RunContext), when a run first
/// needs the packs; the answer is cached for the rest of that context's life.
/// Implementations must be `Send + Sync` because a run fans files out over a
/// rayon pool.
pub trait RulePackSource: Debug + Send + Sync {
    /// The packs this source yields, in layering order: a later pack replaces an
    /// earlier pack's rule when the ids collide.
    ///
    /// # Errors
    ///
    /// When the host cannot produce the packs. The run reports the error rather
    /// than linting with none of them.
    fn packs(&self) -> anyhow::Result<Vec<RulePack>>;
}

/// One rule pack: an identity, its YAML rule documents, and optional path-ignore
/// globs.
///
/// `documents` are complete ast-grep rule files, parsed through the same
/// `from_yaml_string` call a directory's files use. A document may hold several
/// rules. `path_ignores` apply to every rule the pack declares, in addition to
/// the `ignores:` a rule's own YAML declares; the runner treats both as the same
/// defaults, which `[per-file-ignores]` can replace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulePack {
    /// Stable identity of the pack. It enters the engine's cache key alongside a
    /// digest of the content, so two packs with different ids never share a cache.
    pub id: String,
    /// Complete YAML rule documents, each parsed like a rule file on disk.
    #[serde(default)]
    pub documents: Vec<String>,
    /// Glob strings excluding paths from every rule in the pack.
    #[serde(default)]
    pub path_ignores: Vec<String>,
}

impl RulePack {
    /// A pack with `id` holding `documents` and no pack-level path ignores.
    #[must_use]
    pub fn new(id: impl Into<String>, documents: impl IntoIterator<Item = String>) -> Self {
        Self {
            id: id.into(),
            documents: documents.into_iter().collect(),
            path_ignores: Vec::new(),
        }
    }

    /// Add pack-level path-ignore globs.
    #[must_use]
    pub fn with_path_ignores(mut self, globs: impl IntoIterator<Item = String>) -> Self {
        self.path_ignores.extend(globs);
        self
    }

    /// A blake3 digest of this pack's id and content.
    #[must_use]
    pub fn digest(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        feed(&mut hasher, &self.id);
        for document in &self.documents {
            feed(&mut hasher, document);
        }
        for glob in &self.path_ignores {
            feed(&mut hasher, glob);
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// A blake3 digest of `packs`' ids and content, in order.
///
/// Folded into the ast-grep engine's options, and so into its result-cache key:
/// a changed pack never serves a result computed from the old one. The digest
/// is length-prefixed so `["ab", "c"]` and `["a", "bc"]` cannot collide.
#[must_use]
pub fn digest(packs: &[RulePack]) -> String {
    let mut hasher = blake3::Hasher::new();
    for pack in packs {
        feed(&mut hasher, &pack.id);
        for document in &pack.documents {
            feed(&mut hasher, document);
        }
        for glob in &pack.path_ignores {
            feed(&mut hasher, glob);
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn feed(hasher: &mut blake3::Hasher, text: &str) {
    hasher.update(&(text.len() as u64).to_le_bytes());
    hasher.update(text.as_bytes());
}

/// The provided [`RulePackSource`]: every `*.yml` / `*.yaml` file under each
/// directory, one pack per directory.
///
/// Test files (`*-test.yml`) and `utils.yml` are skipped, exactly as the engine's
/// directory loader skips them. Global utils are a directory-config feature and
/// are not carried by a pack; a rule that references one belongs in
/// `[rules] dirs` until packs support them.
#[derive(Debug, Clone)]
pub struct DirectoryRulePackSource {
    dirs: Vec<PathBuf>,
}

impl DirectoryRulePackSource {
    /// A source over `dirs`.
    pub fn new(dirs: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        Self {
            dirs: dirs.into_iter().map(Into::into).collect(),
        }
    }
}

impl RulePackSource for DirectoryRulePackSource {
    fn packs(&self) -> anyhow::Result<Vec<RulePack>> {
        let mut packs = Vec::with_capacity(self.dirs.len());
        for (index, dir) in self.dirs.iter().enumerate() {
            if !dir.is_dir() {
                continue;
            }
            let mut paths = Vec::new();
            collect_rule_files(dir, &mut paths)?;
            paths.sort();
            paths.dedup();
            let mut documents = Vec::with_capacity(paths.len());
            for path in paths {
                documents.push(
                    fs::read_to_string(&path)
                        .map_err(|error| anyhow::anyhow!("reading ast-grep rule file {}: {error}", path.display()))?,
                );
            }
            // The position, not the absolute path, names a directory pack: the
            // same rules in another checkout must hash alike (ADR 0077).
            packs.push(RulePack::new(format!("rules-dir-{index}"), documents));
        }
        Ok(packs)
    }
}

fn collect_rule_files(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(anyhow::anyhow!("reading rule directory {}: {error}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|error| anyhow::anyhow!("reading rule directory {}: {error}", dir.display()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| anyhow::anyhow!("reading rule directory {}: {error}", dir.display()))?;
        if file_type.is_dir() {
            collect_rule_files(&path, out)?;
        } else if file_type.is_file() && is_rule_file(&path) {
            out.push(path);
        }
    }
    Ok(())
}

/// A YAML file holding rules: not an ast-grep test corpus and not a utils file.
fn is_rule_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let yaml = name.ends_with(".yml") || name.ends_with(".yaml");
    yaml && !name.ends_with("-test.yml") && !name.ends_with("-test.yaml") && name != "utils.yml" && name != "utils.yaml"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_tracks_content_and_identity() {
        let base = RulePack::new("a", ["id: x\nlanguage: rust\n".to_string()]);
        let changed = RulePack::new("a", ["id: x\nlanguage: go\n".to_string()]);
        let renamed = RulePack::new("b", [base.documents[0].clone()]);
        assert_ne!(base.digest(), changed.digest(), "content changes the digest");
        assert_ne!(base.digest(), renamed.digest(), "the id changes the digest");
        assert_eq!(base.digest(), base.clone().digest(), "the digest is stable");
    }

    #[test]
    fn concatenated_documents_do_not_collide_with_a_joined_one() {
        let split = RulePack::new("p", ["ab".to_string(), "c".to_string()]);
        let joined = RulePack::new("p", ["a".to_string(), "bc".to_string()]);
        assert_ne!(digest(&[split]), digest(&[joined]));
    }

    #[test]
    fn the_directory_source_reads_rule_files_and_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path().join("rules");
        fs::create_dir_all(rules.join("nested")).unwrap();
        fs::write(rules.join("a.yml"), "id: a\nlanguage: rust\n").unwrap();
        fs::write(rules.join("nested/b.yaml"), "id: b\nlanguage: go\n").unwrap();
        fs::write(rules.join("a-test.yml"), "valid: []\n").unwrap();
        fs::write(rules.join("utils.yml"), "- id: helper\n  language: rust\n").unwrap();
        fs::write(rules.join("notes.txt"), "not a rule\n").unwrap();

        let packs = DirectoryRulePackSource::new([rules]).packs().unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "rules-dir-0");
        assert_eq!(
            packs[0].documents.len(),
            2,
            "only the two rule files: {:?}",
            packs[0].documents
        );
    }

    #[test]
    fn a_missing_directory_yields_no_pack() {
        let dir = tempfile::tempdir().unwrap();
        let packs = DirectoryRulePackSource::new([dir.path().join("absent")])
            .packs()
            .unwrap();
        assert!(packs.is_empty());
    }
}
