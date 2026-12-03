//! `--fix` for project findings: the edits an engine attached are committed to the file they
//! belong to, the same way the per-file tier commits its own.
//!
//! A project check ran over the contents the host loaded, so its edits are byte offsets into
//! exactly those bytes. They are applied only while the file on disk still equals what was loaded;
//! a file that changed underneath (an editor, a formatter) is left alone and its findings stay.

use std::path::Path;

use super::super::edits::apply_edits_indexed;
use super::super::write::write_atomic;
use super::FixMode;
use crate::engine::Diagnostic;
use crate::filter::is_hash_stamped_source;

/// What `--fix` did to one file's project findings.
#[derive(Debug, Default)]
pub(super) struct Applied {
    /// Findings resolved by a committed edit group (and so removed from the report).
    pub(super) fixed: usize,
    /// `--fix` was requested but withheld because the file is hash-stamped as generated.
    pub(super) withheld_generated: bool,
}

/// Commit the fixes of `diagnostics` to `path` when `mode` asks for it, and drop the findings they
/// resolved. Without `--fix` the edits are cleared, so a report never advertises a fix that was not
/// offered; under `--fix` an edit that could not be applied is cleared too, for the same reason.
pub(super) fn resolve(path: &Path, loaded: Option<&str>, diagnostics: &mut Vec<Diagnostic>, mode: FixMode) -> Applied {
    let mut applied = Applied::default();
    if mode.apply
        && let Some(loaded) = loaded
        && diagnostics
            .iter()
            .any(|d| !d.applicable_edits(mode.unsafe_fixes).is_empty())
    {
        if !mode.generated && is_hash_stamped_source(loaded) {
            tracing::debug!(path = %path.display(), "skipping --fix on generated file");
            applied.withheld_generated = true;
        } else {
            applied.fixed = commit(path, loaded, diagnostics, mode.unsafe_fixes);
        }
    }
    for diagnostic in diagnostics.iter_mut() {
        diagnostic.clear_fixes();
        // The rewrite moved every offset in the file: a span into the old content would point elsewhere.
        if applied.fixed > 0 {
            diagnostic.span = None;
        }
    }
    applied
}

/// Apply every fix group to `path` in one write and remove the findings whose group was committed.
fn commit(path: &Path, loaded: &str, diagnostics: &mut Vec<Diagnostic>, unsafe_fixes: bool) -> usize {
    let fixable: Vec<usize> = (0..diagnostics.len())
        .filter(|&i| !diagnostics[i].applicable_edits(unsafe_fixes).is_empty())
        .collect();
    let groups: Vec<&[crate::engine::Edit]> = fixable
        .iter()
        .map(|&i| diagnostics[i].applicable_edits(unsafe_fixes))
        .collect();
    match std::fs::read_to_string(path) {
        Ok(now) if now == loaded => {}
        _ => {
            tracing::warn!(path = %path.display(), "project fix skipped: the file changed since it was checked");
            return 0;
        }
    }
    let Some((rewritten, taken)) = apply_edits_indexed(loaded, &groups) else {
        return 0;
    };
    if let Err(error) = write_atomic(path, &rewritten) {
        tracing::warn!(path = %path.display(), %error, "project fix not written");
        return 0;
    }
    let resolved: Vec<usize> = taken.into_iter().map(|group| fixable[group]).collect();
    let mut index = 0usize;
    diagnostics.retain(|_| {
        let keep = !resolved.contains(&index);
        index += 1;
        keep
    });
    resolved.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Applicability, Edit, Fix, Severity};

    fn unsafe_finding() -> Diagnostic {
        Diagnostic::new("e", Severity::Warning, "t")
            .with_fixes(vec![Fix::new(Applicability::Unsafe, vec![Edit::new(0, 1, "B")])])
    }

    fn resolved(unsafe_fixes: bool) -> (String, usize) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        std::fs::write(&path, "abc").unwrap();
        let mut diagnostics = vec![unsafe_finding()];
        let mode = FixMode {
            apply: true,
            generated: false,
            unsafe_fixes,
        };
        let applied = resolve(&path, Some("abc"), &mut diagnostics, mode);
        (std::fs::read_to_string(&path).unwrap(), applied.fixed)
    }

    #[test]
    fn a_project_fix_marked_unsafe_is_left_alone_by_default() {
        assert_eq!(resolved(false), ("abc".to_owned(), 0));
    }

    #[test]
    fn a_project_fix_marked_unsafe_is_applied_under_unsafe_fixes() {
        assert_eq!(resolved(true), ("Bbc".to_owned(), 1));
    }
}
