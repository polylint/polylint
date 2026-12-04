//! Revision and history queries — everything that names a commit.
//!
//! Split from the parent module because these helpers share an input class the
//! index queries do not have: revisions arriving from untrusted stdin (the
//! pre-push hook's remote/local SHA pairs). They therefore share one guard,
//! [`validate_revision`], which keeps a value that git would parse as an option
//! out of the argument vector. Keeping them together keeps that guard next to
//! every call site it exists for.

use std::path::{Path, PathBuf};

use tracing::instrument;

use super::{Error, git_cmd, path_from_git_bytes, zsplit};
use crate::process::Cmd;

/// Reject a revision that git would misinterpret as an option.
///
/// Revisions reaching us from untrusted input — notably the SHAs parsed from
/// the pre-push hook's stdin — must never begin with `-`, or git parses them as
/// a flag instead of an object name. That is an argument-injection vector even
/// though we never route these values through a shell (`Cmd::arg`, not `sh -c`).
fn validate_revision(rev: &str) -> Result<(), Error> {
    if rev.starts_with('-') {
        return Err(Error::InvalidRevision {
            old: rev.to_string(),
            new: String::new(),
        });
    }
    Ok(())
}

/// The files a revision range changed, including deletions, so a committed deletion still triggers
/// a whole-project hook. [`changed_since`] uses the same range narrowed to paths that still exist,
/// so a deleted file recreated as untracked is not handed to the linter.
#[instrument(level = "trace")]
pub fn get_changed_files(old: &str, new: &str, root: &Path) -> Result<Vec<PathBuf>, Error> {
    changed_paths(old, new, root, "ACMRTD")
}

/// The paths a range changed, restricted to the status letters in `filter`.
///
/// `filter` is what keeps `changed_since` from treating a deletion as a file to lint, while
/// [`get_changed_files`] keeps `D` so a deletion can still trigger a whole-project hook.
fn changed_paths(old: &str, new: &str, root: &Path, filter: &str) -> Result<Vec<PathBuf>, Error> {
    if old.starts_with('-') || new.starts_with('-') {
        return Err(Error::InvalidRevision {
            old: old.to_string(),
            new: new.to_string(),
        });
    }

    let build_cmd = |range: String| -> Result<Cmd, Error> {
        let mut cmd = git_cmd("get changed files")?;
        cmd.current_dir(root)
            .arg("diff")
            .arg("--name-only")
            .arg(format!("--diff-filter={filter}"))
            .arg("--no-ext-diff")
            // Repo-relative paths whatever the caller's `diff.relative` config says, so every
            // result can be joined to the repository top exactly once.
            .arg("--no-relative")
            .arg("-z")
            .arg(range)
            .arg("--")
            .arg(root);
        Ok(cmd)
    };

    let output = build_cmd(format!("{old}...{new}"))?.check(false).output()?;
    if output.status.success() {
        return Ok(zsplit(&output.stdout)?);
    }

    let output = build_cmd(format!("{old}..{new}"))?.check(true).output()?;
    Ok(zsplit(&output.stdout)?)
}

/// The files a revision range changed, resolved against the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFiles {
    /// Absolute paths of the changed files that still exist, renames as their new path.
    /// Deleted files are not listed. Only files at or under the directory the query ran in.
    pub files: Vec<PathBuf>,
    /// `true` when the two histories share no merge base and the direct `rev..to` range was
    /// used instead of the `rev...to` merge-base range.
    pub two_dot_fallback: bool,
}

/// Run `git <args>` in `root`; its trimmed stdout on success, `None` on a non-zero exit.
fn git_stdout(summary: &str, root: &Path, args: &[&str]) -> Result<Option<String>, Error> {
    let output = git_cmd(summary)?.current_dir(root).args(args).check(false).output()?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
}

/// The top-level directory of the repository `root` is in.
///
/// `git_stdout` trims its output, which would eat a leading or trailing space in the directory
/// name; only the terminating newline is dropped here so the path is the one git named.
pub(super) fn repository_top(root: &Path) -> Result<PathBuf, Error> {
    let output = git_cmd("find the repository root")?
        .current_dir(root)
        .args(["rev-parse", "--show-toplevel"])
        .check(false)
        .output()?;
    if !output.status.success() {
        return Err(Error::ChangedSince(format!(
            "{} is not inside a git repository, so --changed-since has nothing to compare",
            root.display()
        )));
    }
    let raw = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    // Callers look these paths up by their canonical form (the CLI resolves its working directory
    // that way), so build the map from the same normalised form.
    Ok(super::canonical_path(&path_from_git_bytes(raw)?))
}

/// Whether `rev` and `to` share a merge base.
/// The merge base commit of `rev` and `to`.
///
/// # Errors
///
/// When the two histories share no merge base, or git cannot resolve one.
pub(super) fn merge_base(rev: &str, to: &str, root: &Path) -> Result<String, Error> {
    git_stdout("find the merge base", root, &["merge-base", rev, to])?
        .ok_or_else(|| Error::ChangedSince(format!("no merge base between `{rev}` and `{to}`")))
}

pub(super) fn has_merge_base(rev: &str, to: &str, root: &Path) -> Result<bool, Error> {
    Ok(git_stdout("find the merge base", root, &["merge-base", rev, to])?.is_some())
}

/// The files changed between `merge-base(rev, to)` and `to` that exist in the working tree.
///
/// Fails, never falls back to "everything", when `root` is not in a git repository, when
/// either revision does not resolve to a commit, or when the repository is a shallow clone
/// with no merge base for the two. Without a merge base in a full clone the direct
/// `rev..to` range is used and [`ChangedFiles::two_dot_fallback`] says so.
#[instrument(level = "trace")]
pub fn changed_since(rev: &str, to: &str, root: &Path) -> Result<ChangedFiles, Error> {
    validate_revision(rev)?;
    validate_revision(to)?;
    let top = repository_top(root)?;
    for name in [rev, to] {
        let spec = format!("{name}^{{commit}}");
        let resolved = git_stdout("resolve a revision", root, &["rev-parse", "--verify", "--quiet", &spec])?;
        if resolved.is_none() {
            let hint = if git_stdout(
                "detect a shallow clone",
                root,
                &["rev-parse", "--is-shallow-repository"],
            )?
            .is_some_and(|v| v == "true")
            {
                " (this is a shallow clone: fetch more history, for example `git fetch --unshallow`)"
            } else {
                ""
            };
            return Err(Error::ChangedSince(format!(
                "revision `{name}` does not resolve to a commit{hint}"
            )));
        }
    }

    let has_merge_base = has_merge_base(rev, to, root)?;
    if !has_merge_base
        && git_stdout(
            "detect a shallow clone",
            root,
            &["rev-parse", "--is-shallow-repository"],
        )?
        .is_some_and(|v| v == "true")
    {
        return Err(Error::ChangedSince(format!(
            "no merge base between `{rev}` and `{to}` in this shallow clone: fetch more history, \
             for example `git fetch --unshallow`"
        )));
    }

    let files = changed_paths(rev, to, root, "ACMRT")?
        .into_iter()
        .map(|relative| top.join(relative))
        .filter(|path| path.is_file())
        .collect();
    Ok(ChangedFiles {
        files,
        two_dot_fallback: !has_merge_base,
    })
}

/// Return `true` if `rev` names an existing, valid git object in `root`.
///
/// Used by the pre-push shim to decide whether the remote tip it was handed on
/// stdin is a commit this repository can reason about.
#[instrument(level = "trace")]
pub fn rev_exists(rev: &str, root: &Path) -> Result<bool, Error> {
    validate_revision(rev)?;
    let mut cmd = git_cmd("git cat-file")?;
    let status = cmd
        .current_dir(root)
        .arg("cat-file")
        .arg("-e")
        .arg(rev)
        .check(false)
        .status()?;

    if status.success() {
        return Ok(true);
    }
    if status.code() == Some(1) {
        return Ok(false);
    }

    cmd.check_status(status)?;
    Ok(false)
}

/// Return `true` if `ancestor` is an ancestor of `commit` (via `merge-base`).
///
/// Exit code `0` means yes, `1` means no; any other status is propagated.
#[instrument(level = "trace")]
pub fn is_ancestor(ancestor: &str, commit: &str, root: &Path) -> Result<bool, Error> {
    validate_revision(ancestor)?;
    validate_revision(commit)?;
    let mut cmd = git_cmd("check commit ancestry")?;
    let status = cmd
        .current_dir(root)
        .arg("merge-base")
        .arg("--is-ancestor")
        .arg(ancestor)
        .arg(commit)
        .check(false)
        .status()?;

    if status.success() {
        return Ok(true);
    }
    if status.code() == Some(1) {
        return Ok(false);
    }

    cmd.check_status(status)?;
    Ok(false)
}

/// Commits reachable from `local_sha` that no ref of `remote_name` can reach.
///
/// Ordered oldest-first (`--topo-order --reverse`), so the first element is the
/// earliest commit the remote does not already have.
#[instrument(level = "trace")]
pub fn get_ancestors_not_in_remote(local_sha: &str, remote_name: &str, root: &Path) -> Result<Vec<String>, Error> {
    validate_revision(local_sha)?;
    let output = git_cmd("get ancestors not in remote")?
        .current_dir(root)
        .arg("rev-list")
        .arg(local_sha)
        .arg("--topo-order")
        .arg("--reverse")
        .arg("--not")
        .arg(format!("--remotes={remote_name}"))
        .check(true)
        .output()?;
    Ok(std::str::from_utf8(&output.stdout)?
        .trim_ascii()
        .lines()
        .map(ToString::to_string)
        .collect())
}

/// Root commits (commits with no parents) reachable from `local_sha`.
#[instrument(level = "trace")]
pub fn get_root_commits(local_sha: &str, root: &Path) -> Result<Vec<String>, Error> {
    validate_revision(local_sha)?;
    let output = git_cmd("get root commits")?
        .current_dir(root)
        .arg("rev-list")
        .arg("--max-parents=0")
        .arg(local_sha)
        .check(true)
        .output()?;
    Ok(std::str::from_utf8(&output.stdout)?
        .trim_ascii()
        .lines()
        .map(ToString::to_string)
        .collect())
}

/// Resolve the first parent of `commit` (`<commit>^`), if any.
///
/// Returns `Ok(None)` when `commit` has no parent (e.g. a root commit).
#[instrument(level = "trace")]
pub fn get_parent_commit(commit: &str, root: &Path) -> Result<Option<String>, Error> {
    validate_revision(commit)?;
    let output = git_cmd("get parent commit")?
        .current_dir(root)
        .arg("rev-parse")
        .arg(format!("{commit}^"))
        .check(false)
        .output()?;
    if output.status.success() {
        Ok(Some(std::str::from_utf8(&output.stdout)?.trim_ascii().to_string()))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::TempDir;

    use crate::git::testutil::{commit_file, git_run, init_temp_repo};

    #[test]
    fn revision_functions_reject_option_like_input() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        let evil = "--upload-pack=touch /tmp/pwned";

        assert!(matches!(rev_exists(evil, root), Err(Error::InvalidRevision { .. })));
        assert!(matches!(
            is_ancestor(evil, "HEAD", root),
            Err(Error::InvalidRevision { .. })
        ));
        assert!(matches!(
            is_ancestor("HEAD", evil, root),
            Err(Error::InvalidRevision { .. })
        ));
        assert!(matches!(
            get_ancestors_not_in_remote(evil, "origin", root),
            Err(Error::InvalidRevision { .. })
        ));
        assert!(matches!(
            get_root_commits(evil, root),
            Err(Error::InvalidRevision { .. })
        ));
        assert!(matches!(
            get_parent_commit(evil, root),
            Err(Error::InvalidRevision { .. })
        ));
    }

    fn write_file(repo: &Path, name: &str, body: &str) {
        std::fs::write(repo.join(name), body).expect("write file");
    }

    fn commit_all(repo: &Path, message: &str) -> String {
        git_run(repo, &["add", "-A"]);
        git_run(repo, &["commit", "-q", "-m", message]);
        git_run(repo, &["rev-parse", "HEAD"])
    }

    fn names(repo: &Path, changed: &ChangedFiles) -> Vec<String> {
        let top = crate::git::canonical_path(repo);
        let mut names: Vec<String> = changed
            .files
            .iter()
            .map(|f| f.strip_prefix(&top).expect("under the repo").display().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn changed_since_lists_modified_and_added_files_and_drops_deleted_ones() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "keep.txt", "1");
        write_file(root, "edit.txt", "1");
        write_file(root, "gone.txt", "1");
        let base = commit_all(root, "base");
        write_file(root, "edit.txt", "2");
        write_file(root, "new.txt", "1");
        std::fs::remove_file(root.join("gone.txt")).expect("remove");
        commit_all(root, "change");

        let changed = changed_since(&base, "HEAD", root).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["edit.txt", "new.txt"]);
        assert!(!changed.two_dot_fallback);
    }

    #[test]
    fn a_deleted_file_recreated_untracked_is_not_a_changed_file() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "keep.txt", "1");
        write_file(root, "gone.txt", "1");
        let base = commit_all(root, "base");
        std::fs::remove_file(root.join("gone.txt")).expect("remove");
        commit_all(root, "delete");
        // The path exists in the worktree again, but the range still says it was deleted.
        write_file(root, "gone.txt", "recreated, untracked");

        let changed = changed_since(&base, "HEAD", root).expect("changed_since");

        assert!(
            !names(root, &changed).contains(&"gone.txt".to_owned()),
            "a deletion must not become runnable because an untracked file reused the path"
        );
    }

    #[test]
    fn a_relative_diff_config_does_not_shift_paths_under_the_caller() {
        let repo = init_temp_repo();
        let root = repo.path();
        std::fs::create_dir(root.join("pkg")).expect("pkg dir");
        write_file(root, "pkg/a.txt", "1");
        let base = commit_all(root, "base");
        write_file(root, "pkg/a.txt", "2");
        commit_all(root, "change");
        git_run(root, &["config", "diff.relative", "true"]);

        let changed = changed_since(&base, "HEAD", &root.join("pkg")).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["pkg/a.txt"]);
    }

    #[test]
    fn changed_since_counts_a_rename_as_the_new_path() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "old.txt", "some content that stays the same\n");
        let base = commit_all(root, "base");
        std::fs::rename(root.join("old.txt"), root.join("renamed.txt")).expect("rename");
        commit_all(root, "rename");

        let changed = changed_since(&base, "HEAD", root).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["renamed.txt"]);
    }

    #[test]
    fn changed_since_to_selects_the_end_of_the_range() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "a.txt", "1");
        let base = commit_all(root, "base");
        write_file(root, "b.txt", "1");
        let middle = commit_all(root, "middle");
        write_file(root, "c.txt", "1");
        commit_all(root, "tip");

        let changed = changed_since(&base, &middle, root).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["b.txt"]);
    }

    #[test]
    fn changed_since_diffs_from_the_merge_base() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "a.txt", "1");
        let fork = commit_all(root, "fork point");
        git_run(root, &["branch", "side", &fork]);
        write_file(root, "mainline.txt", "1");
        let mainline = commit_all(root, "mainline only");
        git_run(root, &["checkout", "-q", "side"]);
        write_file(root, "side.txt", "1");
        let side = commit_all(root, "side only");

        let changed = changed_since(&mainline, &side, root).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["side.txt"]);
        assert!(!changed.two_dot_fallback);
    }

    #[test]
    fn changed_since_reports_the_two_dot_fallback_for_unrelated_histories() {
        let repo = init_temp_repo();
        let root = repo.path();
        write_file(root, "first.txt", "1");
        let first = commit_all(root, "first root");
        git_run(root, &["checkout", "-q", "--orphan", "other"]);
        git_run(root, &["rm", "-rfq", "."]);
        write_file(root, "second.txt", "1");
        let second = commit_all(root, "second root");

        let changed = changed_since(&first, &second, root).expect("changed_since");

        assert_eq!(names(root, &changed), vec!["second.txt"]);
        assert!(changed.two_dot_fallback);
    }

    #[test]
    fn a_space_in_the_repository_directory_name_survives_the_top_level_lookup() {
        let dir = TempDir::new().expect("tempdir");
        // Not " repo ": Windows trims trailing spaces in a path component, so the directory
        // the test created would not be the one it then writes into.
        let root = dir.path().join("poly repo");
        std::fs::create_dir(&root).expect("repo dir");
        git_run(&root, &["init", "-q"]);
        git_run(&root, &["config", "user.email", "test@example.com"]);
        git_run(&root, &["config", "user.name", "Test"]);
        git_run(&root, &["config", "commit.gpgsign", "false"]);
        write_file(&root, "a.txt", "1");
        let base = commit_all(&root, "base");
        write_file(&root, "a.txt", "2");
        commit_all(&root, "change");

        let top = repository_top(&root).expect("repository top");
        let changed = changed_since(&base, "HEAD", &root).expect("changed_since");

        assert_eq!(top, crate::git::canonical_path(&root));
        assert_eq!(changed.files, vec![top.join("a.txt")]);
    }

    #[test]
    fn changed_since_rejects_an_unknown_revision() {
        let repo = init_temp_repo();
        commit_file(repo.path(), "a.txt");

        let err = changed_since("no-such-rev", "HEAD", repo.path()).expect_err("unknown revision");

        assert!(
            matches!(&err, Error::ChangedSince(m) if m.contains("no-such-rev")),
            "{err}"
        );
    }

    #[test]
    fn changed_since_rejects_an_option_like_revision() {
        let repo = init_temp_repo();
        commit_file(repo.path(), "a.txt");

        let err = changed_since("--output=/tmp/x", "HEAD", repo.path()).expect_err("option-like revision");

        assert!(matches!(err, Error::InvalidRevision { .. }));
    }

    #[test]
    fn changed_since_rejects_a_directory_outside_a_repository() {
        let dir = TempDir::new().expect("tempdir");

        let err = changed_since("HEAD", "HEAD", dir.path()).expect_err("not a repository");

        assert!(
            matches!(&err, Error::ChangedSince(m) if m.contains("not inside a git repository")),
            "{err}"
        );
    }

    #[test]
    fn changed_since_rejects_a_shallow_clone_without_the_revision() {
        let origin = init_temp_repo();
        write_file(origin.path(), "a.txt", "1");
        commit_all(origin.path(), "one");
        write_file(origin.path(), "b.txt", "1");
        commit_all(origin.path(), "two");
        let clone = TempDir::new().expect("tempdir");
        let url = format!("file://{}", origin.path().display());
        git_run(clone.path(), &["clone", "-q", "--depth", "1", &url, "work"]);

        let err = changed_since("HEAD~1", "HEAD", &clone.path().join("work")).expect_err("revision is not fetched");

        assert!(matches!(&err, Error::ChangedSince(m) if m.contains("HEAD~1")), "{err}");
    }

    #[test]
    fn changed_since_rejects_a_shallow_clone_without_a_merge_base() {
        let origin = init_temp_repo();
        let root = origin.path();
        write_file(root, "a.txt", "1");
        let fork = commit_all(root, "fork point");
        git_run(root, &["branch", "side", &fork]);
        write_file(root, "mainline.txt", "1");
        commit_all(root, "mainline only");
        git_run(root, &["checkout", "-q", "side"]);
        write_file(root, "side.txt", "1");
        commit_all(root, "side only");
        let clone = TempDir::new().expect("tempdir");
        let url = format!("file://{}", root.display());
        git_run(
            clone.path(),
            &["clone", "-q", "--depth", "1", "--no-single-branch", &url, "work"],
        );
        let work = clone.path().join("work");
        let main = git_run(&work, &["branch", "-r", "--list", "origin/m*"]);
        let main = main.split_whitespace().next().expect("remote main branch").to_string();

        let err = changed_since(&main, "origin/side", &work).expect_err("no merge base in a shallow clone");

        assert!(matches!(&err, Error::ChangedSince(m) if m.contains("shallow")), "{err}");
    }

    #[test]
    fn rev_exists_distinguishes_real_and_bogus_revisions() {
        let repo = init_temp_repo();
        let head = commit_file(repo.path(), "a.txt");
        assert!(rev_exists(&head, repo.path()).expect("rev_exists"));
        assert!(!rev_exists("0000000000000000000000000000000000000000", repo.path()).expect("rev_exists"));
    }

    #[test]
    fn is_ancestor_reports_parentage() {
        let repo = init_temp_repo();
        let first = commit_file(repo.path(), "a.txt");
        let second = commit_file(repo.path(), "b.txt");
        assert!(is_ancestor(&first, &second, repo.path()).expect("is_ancestor"));
        assert!(!is_ancestor(&second, &first, repo.path()).expect("is_ancestor"));
    }

    #[test]
    fn get_parent_commit_resolves_first_parent() {
        let repo = init_temp_repo();
        let first = commit_file(repo.path(), "a.txt");
        let second = commit_file(repo.path(), "b.txt");
        let parent = get_parent_commit(&second, repo.path()).expect("parent");
        assert_eq!(parent.as_deref(), Some(first.as_str()));
        assert_eq!(get_parent_commit(&first, repo.path()).expect("parent"), None);
    }

    #[test]
    fn get_root_commits_lists_only_the_root() {
        let repo = init_temp_repo();
        let first = commit_file(repo.path(), "a.txt");
        let second = commit_file(repo.path(), "b.txt");
        let roots = get_root_commits(&second, repo.path()).expect("roots");
        assert_eq!(roots, vec![first]);
    }
}
