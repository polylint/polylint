//! The opt-in account of every file a lint run took on, clean ones included.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use poly_core::{FileOutcome, LintRun, RunEvents};

/// What the per-file tier did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileDisposition {
    /// Linted in this run or answered from the result cache, with or without findings.
    Checked,
    /// Declined; [`LintRun::skipped`] carries the reason.
    Skipped,
    /// The run failed on it; [`LintRun::errors`] carries the message.
    Errored,
}

/// One file of a [`FileInventory`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InventoryFile {
    /// The file, spelled as the run's results spell it: relative to the request's root.
    pub path: PathBuf,
    /// What became of it.
    pub disposition: FileDisposition,
}

/// Every file a lint run discovered and what became of it; see
/// [`Linter::lint_with_inventory`](crate::Linter::lint_with_inventory).
///
/// It covers the per-file tier, where each discovered file has exactly one disposition, so
/// `checked` always equals [`LintRun::checked`]. [`LintRun::skipped`] and [`LintRun::errors`] can
/// hold more than `skipped` and `errored` count: a named path no engine covers, and what a
/// whole-project check reported after the files were counted. A path an exclude rule pruned was
/// never discovered: [`LintRun::discovery`] accounts for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileInventory {
    /// The files, sorted by path: all of them, or the first ones up to the requested limit.
    pub files: Vec<InventoryFile>,
    /// Files checked, listed or not.
    pub checked: usize,
    /// Files skipped, listed or not.
    pub skipped: usize,
    /// Files the run failed on, listed or not.
    pub errored: usize,
    /// Files counted above that the limit kept out of `files`. A path the request names twice is
    /// counted twice here and in the totals, as in the run's own counts, but listed once.
    pub omitted: usize,
    /// Paths discovery could not read. What is beneath them is in no count here.
    pub unread: Vec<PathBuf>,
}

impl FileInventory {
    /// Whether `files` names every file under the requested paths that no exclude rule pruned and
    /// poly recognises: the limit omitted none, and discovery could read every directory.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.omitted == 0 && self.unread.is_empty()
    }
}

/// Collects a run's file outcomes, holding at most `limit` paths at any time.
#[derive(Debug)]
pub(crate) struct Collector {
    limit: usize,
    seen: Mutex<Seen>,
}

#[derive(Debug, Default)]
struct Seen {
    files: BTreeMap<PathBuf, FileDisposition>,
    checked: usize,
    skipped: usize,
    errored: usize,
    omitted: usize,
}

impl Collector {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            seen: Mutex::default(),
        }
    }

    /// The inventory of the finished `run`, its paths spelled relative to `root` as the run's are.
    pub(crate) fn finish(&self, run: &LintRun, root: Option<&Path>) -> FileInventory {
        let relative = |path: &Path| {
            root.and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path)
                .to_path_buf()
        };
        let seen = std::mem::take(&mut *self.seen());
        FileInventory {
            omitted: seen.omitted,
            files: seen
                .files
                .into_iter()
                .map(|(path, disposition)| InventoryFile {
                    path: relative(&path),
                    disposition,
                })
                .collect(),
            checked: seen.checked,
            skipped: seen.skipped,
            errored: seen.errored,
            unread: run
                .discovery
                .walk_errors
                .iter()
                .map(|(path, _)| relative(path))
                .collect(),
        }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RunEvents for Collector {
    fn file_done(&self, file: &Path, outcome: FileOutcome<'_>) {
        let mut seen = self.seen();
        let disposition = match outcome {
            FileOutcome::Checked | FileOutcome::Uncached | FileOutcome::Cached => {
                seen.checked += 1;
                FileDisposition::Checked
            }
            FileOutcome::Skipped(_) => {
                seen.skipped += 1;
                FileDisposition::Skipped
            }
            FileOutcome::Errored => {
                seen.errored += 1;
                FileDisposition::Errored
            }
        };
        // Files finish in any order, so a full list gives up its last path for an earlier one:
        // which files a bounded inventory names must not depend on scheduling.
        seen.files.insert(file.to_path_buf(), disposition);
        if seen.files.len() > self.limit {
            seen.files.pop_last();
            seen.omitted += 1;
        }
    }
}
