//! An in-memory config resolves its relative paths against the supplied base directory, never the
//! process working directory: the two can differ whenever a caller holds a config for a root it is
//! not currently standing in.

use std::path::{Path, PathBuf};

use poly_config::{LocalPathResolver, PolyConfig};

/// Restore the working directory on drop, so a failing assertion cannot leave the rest of the
/// process — or a later test in this binary — in the decoy directory.
struct CwdGuard(PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        std::env::set_current_dir(&self.0).expect("restore the working directory");
    }
}

fn enter(dir: &Path) -> CwdGuard {
    let previous = std::env::current_dir().expect("read the working directory");
    std::env::set_current_dir(dir).expect("enter the decoy directory");
    CwdGuard(previous)
}

#[test]
fn base_dir_wins_over_the_working_directory() {
    let base = tempfile::tempdir().unwrap();
    std::fs::write(base.path().join("shared.toml"), "[defaults]\nline_length = 77\n").unwrap();

    // A decoy at the process working directory: if any relative path fell back to
    // `current_dir()`, these values would win.
    let decoy = tempfile::tempdir().unwrap();
    std::fs::write(decoy.path().join("shared.toml"), "[defaults]\nline_length = 99\n").unwrap();
    std::fs::write(decoy.path().join("poly.local.toml"), "[defaults]\nline_length = 111\n").unwrap();

    let src = "extends = [\"./shared.toml\"]\n[rules]\ndirs = [\"rules\"]\n[cache]\ndir = \"cache\"\n";
    let _guard = enter(decoy.path());
    let config = PolyConfig::from_toml_str(src, base.path(), &LocalPathResolver).expect("load in memory");

    assert_eq!(
        config.defaults.line_length, 77,
        "the extends base is base_dir's, not the cwd's"
    );
    assert_eq!(
        config.rules.dirs,
        vec![base.path().join("rules").to_string_lossy().into_owned()],
        "a relative rules dir anchors at base_dir"
    );
    assert_eq!(
        config.cache.dir,
        Some(base.path().join("cache").to_string_lossy().into_owned()),
        "a relative cache dir anchors at base_dir"
    );
}
