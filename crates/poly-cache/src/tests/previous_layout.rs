//! A cache written by the previous version is read: the fixture is a cache directory as that version left it, so
//! the layout is pinned by bytes on disk and not by what the current `put` happens to write.

use super::*;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/previous-layout");

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn fixture_key(hex: &str) -> CacheKey {
    CacheKey(hex.to_owned())
}

#[test]
fn the_fixture_is_at_the_current_format_version() {
    let version = std::fs::read_to_string(Path::new(FIXTURE).join("VERSION")).expect("fixture VERSION");
    assert_eq!(
        version.trim(),
        CACHE_FORMAT_VERSION,
        "a format bump leaves an old cache unreadable on purpose; regenerate the fixture to match, and say so in the changelog"
    );
}

#[test]
fn a_run_opened_cache_serves_entries_written_by_the_previous_version() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("cache");
    copy_tree(Path::new(FIXTURE), &root);

    let store: Arc<dyn CacheStore> =
        Arc::new(LocalDirStore::open_for_run(Some(&root), dir.path(), true).expect("open the run cache"));

    let fmt = fixture_key("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
    assert_eq!(
        store.get(Namespace::Fmt, &fmt).as_deref(),
        Some(&b"\x01formatted by the previous version\n"[..])
    );
    let lint = fixture_key("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210");
    assert_eq!(store.get(Namespace::Lint, &lint).as_deref(), Some(&b"[]"[..]));
    assert_eq!(
        store.get(Namespace::Hook, &fmt),
        None,
        "an entry is read from its own namespace only"
    );
}
