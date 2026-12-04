//! Baseline files: record the findings a tree already has, then classify a later run against them
//! so only findings that appeared since the baseline fail a gate (ADR 0108).
//!
//! A baseline is a plain JSON file, committed next to `poly.toml`. It records the **fingerprint**
//! of every finding (ADR 0087), plus the rule id, path, severity and title for a human reading the
//! diff. A fingerprint follows a finding across line moves and reindents and changes when the
//! offending line text changes, so editing the line is a new finding while moving unrelated code
//! above it is not.
//!
//! Paths in a baseline — in a finding and in the scope — are spelled relative to **the baseline
//! file's own directory**, not the run's working directory. The bytes are therefore the same
//! whether poly was invoked from the repository root, a subdirectory, or CI, and the file is
//! stable across machines. The fingerprint is recomputed from the baseline directory when a run is
//! compared, so the two agree.
//!
//! Output is deterministic: findings and scope are sorted, keys are emitted in a fixed order, and
//! the file ends in one newline. Writing the same tree twice produces the same bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::finding_ids::{identities_under, slash_path};
use crate::report::POLY_VERSION;
use crate::runner::LintRun;
use crate::{ConfigFingerprint, Severity};
use poly_engine_api::engine::BaselineState;

/// The version of the baseline file's shape. Additive changes keep it; a removed or retyped field
/// bumps it and adds `schemas/baseline.v<N>.schema.json`.
pub const BASELINE_SCHEMA_VERSION: u32 = 1;

/// The file `poly baseline write` writes when `-o` names none.
pub const BASELINE_FILE_NAME: &str = "poly.baseline.json";

/// The committed schema of [`Baseline`], as published.
pub const BASELINE_SCHEMA: &str = include_str!("../../../schemas/baseline.v1.schema.json");

/// The committed baseline schema, parsed.
///
/// # Panics
///
/// Never in a tested build: a test parses the embedded text.
#[must_use]
pub fn baseline_schema() -> Value {
    serde_json::from_str(BASELINE_SCHEMA).expect("the committed baseline schema is JSON")
}

/// The findings a tree had when the baseline was written, plus what is needed to tell whether a
/// later run is comparable at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Baseline {
    /// The configuration fingerprints of the run that wrote the baseline, in the same shape the
    /// lint document carries (`ConfigFingerprint`). A run whose own fingerprints differ is
    /// flagged, not refused: the ruleset moved, so the comparison is less trustworthy.
    pub configs: Vec<ConfigFingerprint>,
    /// Every finding the run recorded, sorted by path, rule id and fingerprint.
    pub findings: Vec<BaselineFinding>,
    /// The `poly` build that wrote the file, as the lint document stamps it. A later release may
    /// legitimately change what an engine reports, so this is informational only.
    pub poly_version: String,
    /// [`BASELINE_SCHEMA_VERSION`].
    #[cfg_attr(feature = "schemars", schemars(extend("const" = 1)))]
    pub schema_version: u32,
    /// The paths the baseline covers, spelled relative to the baseline file's directory, sorted.
    /// `.` means the whole tree.
    pub scope: Vec<String>,
}

/// One recorded finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct BaselineFinding {
    /// The finding's fingerprint (`poly1:<hex>`, ADR 0087), stable across line moves.
    pub fingerprint: String,
    /// The file the finding was in, relative to the baseline file's directory.
    pub path: String,
    /// The stable rule id (`<engine>/<code>`), so the entry is readable without decoding the hash.
    pub rule_id: String,
    /// The severity the finding had. Not part of its identity: a rule that changes severity keeps
    /// the entry, and `--baseline-fail-on new` still decides the exit code from the current run.
    pub severity: Severity,
    /// The finding's one-line title, for the same reason as [`rule_id`](Self::rule_id).
    pub title: String,
}

impl Baseline {
    /// Record every finding of `run`, with paths spelled relative to `base` (the absolute directory
    /// the baseline file lives in) and `scope` as [`scope_of`] spells it.
    ///
    /// Suppressed findings are absent from `run.results`, so they are never recorded: a
    /// suppression is an instruction, and the baseline does not need to repeat it.
    #[must_use]
    pub fn from_run(run: &LintRun, base: &Path, scope: Vec<String>) -> Self {
        let mut findings: Vec<BaselineFinding> = run
            .results
            .iter()
            .flat_map(|result| {
                let path = relative_path(&result.path, base);
                let identities = identities_under(result, base);
                result
                    .diagnostics
                    .iter()
                    .zip(identities)
                    .map(move |(diagnostic, (rule_id, fingerprint))| BaselineFinding {
                        fingerprint,
                        path: path.clone(),
                        rule_id,
                        severity: diagnostic.severity,
                        title: diagnostic.title.clone(),
                    })
            })
            .collect();
        findings.sort_by(|left, right| {
            (&left.path, &left.rule_id, &left.fingerprint).cmp(&(&right.path, &right.rule_id, &right.fingerprint))
        });
        findings.dedup();
        let mut scope = scope;
        scope.sort();
        scope.dedup();
        Self {
            configs: run.configs.clone(),
            findings,
            poly_version: POLY_VERSION.to_owned(),
            schema_version: BASELINE_SCHEMA_VERSION,
            scope,
        }
    }

    /// The file as it is written: pretty JSON, keys in a fixed order, one trailing newline.
    ///
    /// # Errors
    ///
    /// Only when the value cannot be serialized, which the type does not make possible.
    pub fn to_json(&self) -> Result<String> {
        let mut text = serde_json::to_string_pretty(self).context("serializing the baseline")?;
        text.push('\n');
        Ok(text)
    }

    /// Read and parse `path`, refusing a shape this build does not know.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, is not a baseline, or names a `schema_version` other than
    /// [`BASELINE_SCHEMA_VERSION`]. Unknown fields are ignored, so a newer file with fields this
    /// build does not read still loads.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let baseline: Self =
            serde_json::from_str(&text).with_context(|| format!("parsing {} as a baseline", path.display()))?;
        if baseline.schema_version != BASELINE_SCHEMA_VERSION {
            bail!(
                "{} is baseline schema version {}; this poly writes and reads version {BASELINE_SCHEMA_VERSION}",
                path.display(),
                baseline.schema_version
            );
        }
        Ok(baseline)
    }

    /// Write the baseline to `path`, replacing an existing file.
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<()> {
        let text = self.to_json()?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// The fingerprints this baseline records.
    fn fingerprints(&self) -> BTreeMap<&str, &BaselineFinding> {
        self.findings
            .iter()
            .map(|finding| (finding.fingerprint.as_str(), finding))
            .collect()
    }
}

/// How a run's findings compare to the baseline it was classified by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// Findings absent from the baseline.
    pub new: usize,
    /// Findings the baseline records.
    pub existing: usize,
    /// Recorded findings this run covered and no longer finds — fixed, or gone with their file.
    pub fixed: Vec<BaselineFinding>,
    /// Recorded findings this run did not cover (outside its scope, or in a file it skipped or
    /// failed on), so their absence proves nothing.
    pub outside_scope: Vec<BaselineFinding>,
    /// Whether the run's configuration fingerprints equal the baseline's.
    pub configs_match: bool,
    /// Whether the run covered the same paths the baseline was written over.
    pub scope_match: bool,
    /// The baseline's own scope, for the note a mismatch prints.
    pub baseline_scope: Vec<String>,
}

impl Comparison {
    /// How many recorded findings are now fixed.
    #[must_use]
    pub fn fixed_count(&self) -> usize {
        self.fixed.len()
    }

    /// How many recorded findings this run did not check.
    #[must_use]
    pub fn outside_scope_count(&self) -> usize {
        self.outside_scope.len()
    }
}

/// Set `baseline` on every diagnostic of `run` and report what changed since `baseline`.
///
/// `base` is the absolute directory the baseline file lives in; `scope` is the run's own paths as
/// [`scope_of`] spells them, used to decide whether an unmatched entry is a finding the run
/// confirms is fixed or one it never looked at. A recorded finding in a file the run skipped or
/// failed on, or that discovery left out of the walk (a `[discovery] exclude` / `--exclude` glob,
/// the built-in prune set), is never counted as fixed: its absence proves nothing.
#[must_use]
pub fn compare(run: &mut LintRun, baseline: &Baseline, base: &Path, scope: Vec<String>) -> Comparison {
    let recorded = baseline.fingerprints();
    let unchecked: BTreeSet<String> = run
        .skipped
        .iter()
        .map(|entry| relative_path(&entry.path, base))
        .chain(run.errors.iter().map(|error| relative_path(&error.path, base)))
        .collect();
    let excluded: BTreeSet<String> = run
        .discovery
        .excluded_paths
        .iter()
        .map(|path| relative_path(path, base))
        .collect();
    let mut matched: BTreeSet<String> = BTreeSet::new();
    let mut new = 0;
    let mut existing = 0;
    for result in &mut run.results {
        let identities = identities_under(result, base);
        for (diagnostic, (_, fingerprint)) in result.diagnostics.iter_mut().zip(identities) {
            // Re-spell the fingerprint relative to the baseline's directory, so the document's
            // `fingerprint` and the entry in `fixed_since_baseline` name the same identity even
            // when poly was invoked from a subdirectory.
            diagnostic.fingerprint = Some(fingerprint.clone());
            if recorded.contains_key(fingerprint.as_str()) {
                matched.insert(fingerprint.clone());
                diagnostic.baseline = Some(BaselineState::Existing);
                existing += 1;
            } else {
                diagnostic.baseline = Some(BaselineState::New);
                new += 1;
            }
        }
    }
    let mut fixed = Vec::new();
    let mut outside_scope = Vec::new();
    for finding in &baseline.findings {
        if matched.contains(&finding.fingerprint) {
            continue;
        }
        if !unchecked.contains(&finding.path)
            && !left_out(&finding.path, &excluded)
            && in_scope(&finding.path, &scope, base)
        {
            fixed.push(finding.clone());
        } else {
            outside_scope.push(finding.clone());
        }
    }
    Comparison {
        new,
        existing,
        fixed,
        outside_scope,
        configs_match: baseline.configs == run.configs,
        scope_match: baseline.scope == scope,
        baseline_scope: baseline.scope.clone(),
    }
}

/// `paths` as a baseline spells them: relative to `base`, `/` separators, sorted and deduplicated.
///
/// A path that resolves to `base` itself reads as `.`, the whole-tree scope.
#[must_use]
pub fn scope_of(paths: &[PathBuf], base: &Path) -> Vec<String> {
    let mut scope: Vec<String> = paths
        .iter()
        .map(|path| {
            let spelled = relative_path(path, base);
            if spelled.is_empty() { ".".to_owned() } else { spelled }
        })
        .collect();
    scope.sort();
    scope.dedup();
    scope
}

/// The absolute directory a baseline at `path` is read and written relative to.
///
/// # Errors
///
/// When the working directory cannot be resolved.
pub fn base_dir(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::path::absolute(parent).with_context(|| format!("resolving the directory of {}", path.display()))
}

/// `path` spelled relative to the absolute directory `base`.
fn relative_path(path: &Path, base: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    slash_path(&absolute, Some(base))
}

/// Whether `path` — a baseline path relative to the baseline directory — sits under one of the
/// run's `scope` paths.
///
/// Both sides are resolved against `base` before they are compared, so `..` means the same thing
/// in a scope entry as in a finding path: a baseline in `/repo/sub` covers `../src/a.rs` only when
/// the run's scope really reaches it, and `.` is the baseline's own directory rather than
/// everything. Ordinary descendant matching (`src` covers `src/a.rs`) falls out of the prefix test.
fn in_scope(path: &str, scope: &[String], base: &Path) -> bool {
    let target = resolve_under(base, path);
    scope.iter().any(|entry| target.starts_with(resolve_under(base, entry)))
}

/// `path` as an absolute, lexically normalised path under `base`.
fn resolve_under(base: &Path, path: &str) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in base.join(path).components() {
        match component {
            Component::CurDir => {}
            // A `..` at the root has nothing left to cancel and stays there, so no scope can
            // escape the filesystem root.
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Whether discovery left `path` out of the run: it is an excluded path, or it sits in an excluded
/// directory. Either way the run never read the file, so a recorded finding there is not fixed.
fn left_out(path: &str, excluded: &BTreeSet<String>) -> bool {
    excluded.contains(path)
        || path
            .match_indices('/')
            .any(|(index, _)| excluded.contains(&path[..index]))
}

#[cfg(test)]
mod tests;
