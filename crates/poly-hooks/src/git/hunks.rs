//! The changed line ranges of a revision range, from a zero-context diff.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tracing::instrument;

use super::{Error, git_cmd, path_from_git_bytes};

/// A run of lines on the new side of a diff.
///
/// `count == 0` is a pure deletion: no line of the new file was added or modified, and `start`
/// is the line the deletion follows (0 when it sits at the top of the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
    /// 1-based first line of the hunk on the new side (the preceding line for a deletion).
    pub start: u32,
    /// Number of new-side lines the hunk covers.
    pub count: u32,
}

/// The hunks of every file a revision range changed, keyed by absolute path.
///
/// Built from a zero-context diff with rename detection, so a renamed, partially edited file is
/// keyed by its new path and carries only the lines that really changed. A file that was only
/// renamed, or whose diff is binary, has no entry. Deleted files have none either.
pub type ChangedHunks = BTreeMap<PathBuf, Vec<Hunk>>;

/// The hunks changed between `rev` and `to`, for the files at or under `root`.
///
/// The diff is taken from the merge base of `rev` and `to` **to the working tree**, not to `to`.
/// Findings carry the line numbers of the file on disk, so scoping has to use the same content:
/// diffing to the commit while linting the working tree shifts every range as soon as a changed
/// file has an unstaged edit. In a clean checkout the two are identical; both revisions are
/// expected to have been resolved by [`super::changed_since`] already.
#[instrument(level = "trace")]
pub fn changed_hunks(rev: &str, to: &str, root: &Path) -> Result<ChangedHunks, Error> {
    let top = super::revision::repository_top(root)?;
    let base = if super::revision::has_merge_base(rev, to, root)? {
        super::revision::merge_base(rev, to, root)?
    } else {
        rev.to_owned()
    };
    let output = git_cmd("get changed hunks")?
        .current_dir(root)
        .args(["-c", "core.quotePath=false", "diff"])
        .args([
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--unified=0",
            "--inter-hunk-context=0",
            "--find-renames",
            "--diff-filter=ACMRT",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ])
        .arg(&base)
        .arg("--")
        .arg(root)
        .check(true)
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut hunks = ChangedHunks::new();
    for (relative, file_hunks) in parse_zero_context_diff(&text) {
        let path = path_from_git_bytes(relative.as_bytes())?;
        hunks.entry(top.join(path)).or_default().extend(file_hunks);
    }
    Ok(hunks)
}

/// Parse `git diff --unified=0` into `(new path, hunks)`, in diff order.
///
/// A file with no `@@` hunk (a pure rename, a mode change, a binary file) is omitted.
fn parse_zero_context_diff(diff: &str) -> Vec<(String, Vec<Hunk>)> {
    let mut files: Vec<(String, Vec<Hunk>)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut seen_hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            current = None;
            seen_hunk = false;
            continue;
        }
        if line.starts_with("@@ ") {
            seen_hunk = true;
            if let (Some(index), Some(hunk)) = (current, line.strip_prefix("@@ ").and_then(parse_hunk_header)) {
                files[index].1.push(hunk);
            }
            continue;
        }
        // A `+++` line is a file header only before this file's first hunk. An added source line
        // that itself begins with `+` renders as `+++ …` inside the hunk body, and treating that
        // as a header dropped every later hunk of the file.
        if !seen_hunk && let Some(rest) = line.strip_prefix("+++ ") {
            current = new_path(rest).map(|path| {
                files.push((path, Vec::new()));
                files.len() - 1
            });
        }
    }
    files.retain(|(_, hunks)| !hunks.is_empty());
    files
}

/// The path on a `+++ b/<path>` line; `None` for `/dev/null`.
///
/// Git appends a tab after a path that holds a space and quotes one that holds a control
/// character, a quote or a backslash.
fn new_path(spec: &str) -> Option<String> {
    let spec = spec.trim_end_matches('\t');
    let path = match spec.strip_prefix('"').and_then(|quoted| quoted.strip_suffix('"')) {
        Some(quoted) => unquote(quoted),
        None => spec.to_string(),
    };
    path.strip_prefix("b/").map(str::to_string)
}

/// Undo git's C-style quoting: `\\`, `\"`, `\t`, `\n` and three-digit octal bytes.
fn unquote(quoted: &str) -> String {
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut chars = quoted.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match chars.next() {
            Some(b't') => bytes.push(b'\t'),
            Some(b'n') => bytes.push(b'\n'),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    match chars.next_if(|b| (b'0'..=b'7').contains(b)) {
                        Some(next) => value = value * 8 + u32::from(next - b'0'),
                        None => break,
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The new-side hunk of `-<a>[,<b>] +<c>[,<d>] @@ ...`.
fn parse_hunk_header(rest: &str) -> Option<Hunk> {
    let new_side = rest.split_whitespace().find(|token| token.starts_with('+'))?;
    let (start, count) = match new_side.trim_start_matches('+').split_once(',') {
        Some((start, count)) => (start, count),
        None => (new_side.trim_start_matches('+'), "1"),
    };
    Some(Hunk {
        start: start.parse().ok()?,
        count: count.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::git::testutil::{git_run, init_temp_repo};

    fn hunk(start: u32, count: u32) -> Hunk {
        Hunk { start, count }
    }

    #[test]
    fn parse_reads_added_modified_and_deleted_hunks() {
        let diff = "diff --git a/f.rs b/f.rs\nindex 1..2 100644\n--- a/f.rs\n+++ b/f.rs\n\
                    @@ -3 +3 @@ fn x\n-old\n+new\n@@ -10,2 +10,0 @@\n-a\n-b\n@@ -20,0 +19,3 @@\n+1\n+2\n+3\n";

        let files = parse_zero_context_diff(diff);

        assert_eq!(
            files,
            vec![("f.rs".to_string(), vec![hunk(3, 1), hunk(10, 0), hunk(19, 3)])]
        );
    }

    #[test]
    fn parse_keys_a_renamed_file_by_its_new_path_and_skips_pure_renames_and_deletions() {
        let diff = "diff --git a/old.rs b/new.rs\nsimilarity index 90%\nrename from old.rs\nrename to new.rs\n\
                    --- a/old.rs\n+++ b/new.rs\n@@ -1 +1 @@\n-a\n+b\n\
                    diff --git a/same.rs b/moved.rs\nsimilarity index 100%\nrename from same.rs\nrename to moved.rs\n\
                    diff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";

        assert_eq!(
            parse_zero_context_diff(diff),
            vec![("new.rs".to_string(), vec![hunk(1, 1)])]
        );
    }

    #[test]
    fn parse_handles_paths_with_spaces_and_quoted_escapes() {
        let diff = "diff --git a/a b.rs b/a b.rs\n--- a/a b.rs\t\n+++ b/a b.rs\t\n@@ -1 +1 @@\n-a\n+b\n\
                    diff --git \"a/t\\tab.rs\" \"b/t\\tab.rs\"\n--- \"a/t\\tab.rs\"\n+++ \"b/t\\tab.rs\"\n@@ -2 +2 @@\n-a\n+b\n";

        let names: Vec<String> = parse_zero_context_diff(diff)
            .into_iter()
            .map(|(name, _)| name)
            .collect();

        assert_eq!(names, vec!["a b.rs", "t\tab.rs"]);
    }

    #[test]
    fn an_added_line_that_looks_like_a_header_does_not_end_the_file() {
        let diff = "diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n\
                    @@ -1,0 +2,2 @@\n+++ /dev/null\n+x\n@@ -9 +10 @@\n-a\n+b\n";

        assert_eq!(
            parse_zero_context_diff(diff),
            vec![("f.txt".to_string(), vec![hunk(2, 2), hunk(10, 1)])]
        );
    }

    #[test]
    fn changed_hunks_uses_the_worktree_content_the_findings_carry() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body: String = (1..=10).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.join("f.txt"), &body).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "base"]);
        let base = git_run(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("f.txt"), body.replace("line 5\n", "changed 5\n")).expect("edit");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "change"]);
        // An unstaged edit above the change shifts it from line 5 to line 8 on disk.
        let shifted = format!("one\ntwo\nthree\n{}", body.replace("line 5\n", "changed 5\n"));
        std::fs::write(root.join("f.txt"), shifted).expect("unstaged edit");

        let hunks = changed_hunks(&base, "HEAD", root).expect("hunks");

        let top = root.canonicalize().expect("canonicalize");
        // The worktree diff sees the three inserted lines as their own hunk, and the committed
        // change at its on-disk line.
        assert_eq!(hunks[&top.join("f.txt")], vec![hunk(1, 3), hunk(8, 1)]);
    }

    #[test]
    fn the_users_inter_hunk_context_does_not_fuse_ranges() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.join("f.txt"), &body).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "base"]);
        let base = git_run(root, &["rev-parse", "HEAD"]);
        let edited = body
            .replace("line 3\n", "changed 3\n")
            .replace("line 9\n", "changed 9\n");
        std::fs::write(root.join("f.txt"), edited).expect("edit");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "two changes"]);
        git_run(root, &["config", "diff.interHunkContext", "10"]);

        let hunks = changed_hunks(&base, "HEAD", root).expect("hunks");

        let top = root.canonicalize().expect("canonicalize");
        assert_eq!(hunks[&top.join("f.txt")], vec![hunk(3, 1), hunk(9, 1)]);
    }

    #[test]
    fn changed_hunks_maps_lines_through_a_rename_with_edits() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body = (1..=20).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
        std::fs::write(root.join("old.txt"), &body).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "base"]);
        let base = git_run(root, &["rev-parse", "HEAD"]);
        git_run(root, &["mv", "old.txt", "new.txt"]);
        std::fs::write(root.join("new.txt"), body.replace("line 10\n", "changed 10\n")).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "rename and edit"]);

        let hunks = changed_hunks(&base, "HEAD", root).expect("hunks");

        let top = root.canonicalize().expect("canonicalize");
        assert_eq!(hunks.len(), 1, "{hunks:?}");
        assert_eq!(hunks[&top.join("new.txt")], vec![hunk(10, 1)]);
    }
}
