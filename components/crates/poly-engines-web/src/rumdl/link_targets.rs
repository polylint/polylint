//! The filesystem state a file's relative links depend on, for the lint cache key.
//!
//! `MD057` (relative link target exists) reads the filesystem, so a file's cached verdict goes
//! stale when a target is created, deleted or changes kind while the file itself stays the same.
//! [`salt`] reduces that state to a short string the host folds into the per-file key. A file
//! without relative links has no salt, so its key is the one it always had.
//!
//! Cross-file fragment (`file.md#heading`) verdicts are not read here: they belong to the
//! project check (see [`super::links`]), which the host keys on every Markdown file in the tree.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use rumdl_lib::workspace_index::link_path_part;

/// Inline `[text](target)` / `![alt](target)` destinations, and `[label]: target` definitions.
static LINK_TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)\]\(\s*<?([^)\s>]+)|^ {0,3}\[[^\]]+\]:\s*<?([^\s>]+)").expect("valid regex"));

/// What a link target resolves to on disk.
#[derive(Clone, Copy)]
enum TargetState {
    Missing,
    File,
    Directory,
}

impl TargetState {
    fn of(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => Self::Directory,
            Ok(_) => Self::File,
            Err(_) => Self::Missing,
        }
    }

    fn symbol(self) -> char {
        match self {
            Self::Missing => '-',
            Self::File => 'f',
            Self::Directory => 'd',
        }
    }
}

/// The path part of a relative link target; `None` for URLs, absolute paths and same-file anchors.
fn relative_path(target: &str) -> Option<&str> {
    let path = target.split(['#', '?']).next().unwrap_or_default();
    let is_relative = !path.is_empty() && !path.starts_with('/') && !path.starts_with('\\') && !path.contains(':');
    is_relative.then_some(path)
}

/// One character per relative link target of `content`, in document order, saying whether the
/// target (resolved against `file`'s directory) is missing, a file or a directory; `None` when
/// the content has no relative links.
pub(super) fn salt(file: &Path, content: &str) -> Option<String> {
    let base = file.parent()?;
    let states: String = LINK_TARGET
        .captures_iter(content)
        .filter_map(|caps| caps.get(1).or_else(|| caps.get(2)))
        .filter_map(|target| relative_path(target.as_str()))
        .map(|path| TargetState::of(&base.join(link_path_part(path))).symbol())
        .collect();
    (!states.is_empty()).then_some(states)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_relative_paths_are_targets() {
        for (target, expected) in [
            ("b.md", Some("b.md")),
            ("./docs/b.md#intro", Some("./docs/b.md")),
            ("../b.md?raw=1", Some("../b.md")),
            ("#intro", None),
            ("https://example.com/b.md", None),
            ("mailto:a@b.c", None),
            ("/abs/b.md", None),
            ("", None),
        ] {
            assert_eq!(relative_path(target), expected, "{target}");
        }
    }

    #[test]
    fn percent_encoded_targets_are_checked_under_their_decoded_name() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("a.md");
        let content = "[x](guide%20one.md#top)\n";
        assert_eq!(salt(&file, content).as_deref(), Some("-"));
        std::fs::write(dir.path().join("guide one.md"), "# G\n").expect("write");
        assert_eq!(salt(&file, content).as_deref(), Some("f"));
    }

    #[test]
    fn no_relative_links_means_no_salt() {
        let file = Path::new("/nonexistent/a.md");
        assert_eq!(salt(file, "# A\n\n[x](https://e.com) [y](#a)\n"), None);
    }

    #[test]
    fn each_target_reports_its_state_in_document_order() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("b.md"), "# B\n").expect("write");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        let content = "[a](b.md) ![i](gone.png \"t\") [d](<sub/>)\n\n[ref]: b.md#x\n";
        assert_eq!(salt(&dir.path().join("a.md"), content).as_deref(), Some("f-df"));
    }
}
