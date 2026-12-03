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
/// The range is `merge-base(rev, to)...to`, or `rev..to` when the histories share no merge base,
/// as [`super::changed_since`] does: a change committed after `to` is not part of the requested
/// range. Findings carry the line numbers of the file on disk, though, so each hunk is then
/// mapped from `to` to the working tree through the `to`..worktree diff. Without that mapping an
/// unstaged edit above a changed line would move the finding out of its own hunk. In a clean
/// checkout the mapping is the identity; both revisions are expected to have been resolved by
/// [`super::changed_since`] already.
#[instrument(level = "trace")]
pub fn changed_hunks(rev: &str, to: &str, root: &Path) -> Result<ChangedHunks, Error> {
    let top = super::revision::repository_top(root)?;
    let base = if super::revision::has_merge_base(rev, to, root)? {
        super::revision::merge_base(rev, to, root)?
    } else {
        rev.to_owned()
    };
    let text = zero_context_diff("get changed hunks", &[base.as_str(), to], root)?;
    let mut shifts = worktree_shifts(to, root)?;
    let mut hunks = ChangedHunks::new();
    for (relative, file_hunks) in parse_zero_context_diff(&text) {
        let (path, mapped) = match shifts.remove(&relative) {
            Some(shift) => (shift.path, map_hunks(&file_hunks, &shift.hunks)),
            None => (relative, file_hunks),
        };
        let path = path_from_git_bytes(path.as_bytes())?;
        hunks.entry(top.join(path)).or_default().extend(mapped);
    }
    Ok(hunks)
}

/// Run a zero-context, rename-detecting `git diff` of `revs` at or under `root` and return
/// its stdout.
///
/// Paths are repo-relative whatever the caller's `diff.relative` config says, so every result
/// can be joined to the repository top exactly once.
fn zero_context_diff(summary: &str, revs: &[&str], root: &Path) -> Result<String, Error> {
    let output = git_cmd(summary)?
        .current_dir(root)
        .args(["-c", "core.quotePath=false", "diff"])
        .args([
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--unified=0",
            "--inter-hunk-context=0",
            "--find-renames",
            "--diff-filter=ACMRT",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ])
        .args(revs)
        .arg("--")
        .arg(root)
        .check(true)
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One side of a zero-context diff hunk, as `@@ -<old_start>,<old_count> +<new_start>,<new_count> @@`.
#[derive(Debug, Clone, Copy)]
struct HunkPair {
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
}

/// How a file's line numbers move between `to` and the working tree, plus its on-disk path.
#[derive(Debug)]
struct WorktreeShift {
    /// The worktree-side path (the new path of a rename).
    path: String,
    /// The `to`-side ranges and where they land, in diff order.
    hunks: Vec<HunkPair>,
}

/// The line transformation from `to` to the working tree, keyed by the `to`-side path.
fn worktree_shifts(to: &str, root: &Path) -> Result<BTreeMap<String, WorktreeShift>, Error> {
    let text = zero_context_diff("get the worktree line shift", &[to], root)?;
    Ok(parse_shift_diff(&text).into_iter().collect())
}

/// Parse a zero-context diff into `(old path, shift)`, one entry per changed file.
fn parse_shift_diff(diff: &str) -> Vec<(String, WorktreeShift)> {
    let mut files: Vec<(String, WorktreeShift)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut old_path: Option<String> = None;
    let mut seen_hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            current = None;
            old_path = None;
            seen_hunk = false;
            continue;
        }
        if !seen_hunk && let Some(rest) = line.strip_prefix("--- ") {
            old_path = old_path_of(rest);
            continue;
        }
        if !seen_hunk && let Some(rest) = line.strip_prefix("+++ ") {
            if let (Some(old), Some(new)) = (old_path.take(), new_path(rest)) {
                files.push((
                    old,
                    WorktreeShift {
                        path: new,
                        hunks: Vec::new(),
                    },
                ));
                current = Some(files.len() - 1);
            }
            continue;
        }
        if line.starts_with("@@ ") {
            seen_hunk = true;
            if let (Some(index), Some(pair)) = (current, line.strip_prefix("@@ ").and_then(parse_hunk_pair)) {
                files[index].1.hunks.push(pair);
            }
        }
    }
    files.retain(|(_, shift)| !shift.hunks.is_empty());
    files
}

/// Map each changed hunk of `to` through the worktree line shift, merging what stays adjacent.
fn map_hunks(hunks: &[Hunk], shift: &[HunkPair]) -> Vec<Hunk> {
    let mut mapped = Vec::with_capacity(hunks.len());
    for hunk in hunks {
        if hunk.count == 0 {
            push_deletion(&mut mapped, *hunk, shift);
            continue;
        }
        for line in hunk.start..(hunk.start + hunk.count) {
            if let Some(line) = shift_line(line, shift) {
                push_line(&mut mapped, line);
            }
        }
    }
    mapped
}

/// Append one mapped line, extending the previous range when it is contiguous.
fn push_line(mapped: &mut Vec<Hunk>, line: u32) {
    match mapped.last_mut() {
        Some(last) if last.start + last.count == line => last.count += 1,
        _ => mapped.push(Hunk { start: line, count: 1 }),
    }
}

/// Append a mapped pure deletion: the line it follows on the worktree side.
fn push_deletion(mapped: &mut Vec<Hunk>, hunk: Hunk, shift: &[HunkPair]) {
    if hunk.start == 0 {
        mapped.push(Hunk { start: 0, count: 0 });
        return;
    }
    let start = shift_line(hunk.start, shift)
        .or_else(|| shift_line(hunk.start + 1, shift).map(|after| after.saturating_sub(1)));
    if let Some(start) = start {
        mapped.push(Hunk { start, count: 0 });
    }
}

/// Where line `line` of `to` is in the working tree.
///
/// `None` when the working tree deleted it. A line inside a replacement maps to the first line
/// of the replacement at or after its offset.
fn shift_line(line: u32, shift: &[HunkPair]) -> Option<u32> {
    let mut delta: i64 = 0;
    for pair in shift {
        if pair.old_count == 0 {
            if line <= pair.old_start {
                return u32::try_from(i64::from(line) + delta).ok();
            }
            delta += i64::from(pair.new_count);
            continue;
        }
        if line < pair.old_start {
            return u32::try_from(i64::from(line) + delta).ok();
        }
        if line < pair.old_start + pair.old_count {
            if pair.new_count == 0 {
                return None;
            }
            let offset = line - pair.old_start;
            return Some(pair.new_start + offset.min(pair.new_count - 1));
        }
        delta += i64::from(pair.new_count) - i64::from(pair.old_count);
    }
    u32::try_from(i64::from(line) + delta).ok()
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
    diff_path(spec, "b/")
}

/// The path on a `--- a/<path>` line; `None` for `/dev/null`.
fn old_path_of(spec: &str) -> Option<String> {
    diff_path(spec, "a/")
}

/// The path of a `--- a/<path>` / `+++ b/<path>` header line, unquoted and prefix-stripped.
fn diff_path(spec: &str, prefix: &str) -> Option<String> {
    let spec = spec.trim_end_matches('\t');
    let path = match spec.strip_prefix('"').and_then(|quoted| quoted.strip_suffix('"')) {
        Some(quoted) => unquote(quoted),
        None => spec.to_string(),
    };
    path.strip_prefix(prefix).map(str::to_string)
}

/// Undo git's C-style quoting: `\\`, `\"`, the control escapes (`\a`, `\b`, `\t`, `\n`, `\v`,
/// `\f`, `\r`) and three-digit octal bytes.
fn unquote(quoted: &str) -> String {
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut chars = quoted.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match chars.next() {
            Some(b'a') => bytes.push(0x07),
            Some(b'b') => bytes.push(0x08),
            Some(b't') => bytes.push(b'\t'),
            Some(b'n') => bytes.push(b'\n'),
            Some(b'v') => bytes.push(0x0b),
            Some(b'f') => bytes.push(0x0c),
            Some(b'r') => bytes.push(b'\r'),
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

/// Both sides of a `@@ -<a>[,<b>] +<c>[,<d>] @@ ...` header.
fn parse_hunk_pair(rest: &str) -> Option<HunkPair> {
    let mut tokens = rest.split_whitespace();
    let old = tokens.next()?.strip_prefix('-')?;
    let new = tokens.next()?.strip_prefix('+')?;
    let (old_start, old_count) = parse_hunk_side(old)?;
    let (new_start, new_count) = parse_hunk_side(new)?;
    Some(HunkPair {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

/// The new-side hunk of `-<a>[,<b>] +<c>[,<d>] @@ ...`.
fn parse_hunk_header(rest: &str) -> Option<Hunk> {
    parse_hunk_pair(rest).map(|pair| Hunk {
        start: pair.new_start,
        count: pair.new_count,
    })
}

/// The `<start>[,<count>]` of one side of a hunk header; an omitted count is one line.
fn parse_hunk_side(side: &str) -> Option<(u32, u32)> {
    match side.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((side.parse().ok()?, 1)),
    }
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
    fn unquote_decodes_every_control_escape() {
        assert_eq!(unquote(r"a\rb\ac\bd\te\nf\vg\fh"), "a\rb\u{7}c\u{8}d\te\nf\u{b}g\u{c}h");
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
    fn changed_hunks_maps_the_committed_change_to_the_worktree_lines() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body: String = (1..=10).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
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
        // Only the committed change is in range; the three inserted lines are not part of it,
        // but the change still has to be reported at the line the linter saw on disk.
        assert_eq!(hunks[&top.join("f.txt")], vec![hunk(8, 1)]);
    }

    #[test]
    fn changed_hunks_stops_at_the_requested_endpoint() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body: String = (1..=10).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
        std::fs::write(root.join("f.txt"), &body).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "base"]);
        let base = git_run(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("f.txt"), body.replace("line 5\n", "changed 5\n")).expect("edit");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "first change"]);
        let first = git_run(root, &["rev-parse", "HEAD"]);
        // A later commit inserts two lines above the first change and edits another line.
        let later = format!(
            "zero\nyes\n{}",
            body.replace("line 5\n", "changed 5\n")
                .replace("line 7\n", "changed 7\n")
        );
        std::fs::write(root.join("f.txt"), later).expect("later edit");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "later change"]);

        let hunks = changed_hunks(&base, &first, root).expect("hunks");

        let top = root.canonicalize().expect("canonicalize");
        // `--to first` covers line 5 of that commit only, mapped to its line in the worktree.
        assert_eq!(hunks[&top.join("f.txt")], vec![hunk(7, 1)]);
    }

    #[test]
    fn a_relative_diff_config_does_not_shift_hunk_paths_under_the_caller() {
        let repo = init_temp_repo();
        let root = repo.path();
        std::fs::create_dir(root.join("pkg")).expect("pkg dir");
        let body = "1\n2\n3\n";
        std::fs::write(root.join("pkg/a.txt"), body).expect("write");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "base"]);
        let base = git_run(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("pkg/a.txt"), body.replace("2\n", "two\n")).expect("edit");
        git_run(root, &["add", "-A"]);
        git_run(root, &["commit", "-q", "-m", "change"]);
        git_run(root, &["config", "diff.relative", "true"]);

        let hunks = changed_hunks(&base, "HEAD", &root.join("pkg")).expect("hunks");

        let top = root.canonicalize().expect("canonicalize");
        assert_eq!(hunks[&top.join("pkg/a.txt")], vec![hunk(2, 1)]);
    }

    #[test]
    fn the_users_inter_hunk_context_does_not_fuse_ranges() {
        let repo = init_temp_repo();
        let root = repo.path();
        let body: String = (1..=12).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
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
