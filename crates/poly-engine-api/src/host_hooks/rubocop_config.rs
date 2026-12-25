//! The nearest RuboCop configuration (`.rubocop.yml`) and a digest of the file and its local
//! `inherit_from` chain, used to salt the rbcop lint cache key.
//!
//! rbcop loads the config from a path; the host only needs its path and contents digest so a cache
//! lookup never loads the engine. The search starts at the linted file's directory and climbs to
//! the repository root (the first directory holding `.git`), nearest file wins.
//!
//! It also answers which engine formats a Ruby file ([`Formatter`]): the planner and the `rbcop`
//! engine both ask, so the two never disagree about who writes a file.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::options::OptionsExt;

/// The config file names RuboCop accepts, tried in order within one directory.
const FILE_NAMES: [&str; 2] = [".rubocop.yml", ".rubocop.yaml"];

/// The option that picks the Ruby formatter, read from the `rbcop` engine's table.
pub const FORMATTER_KEY: &str = "formatter";

/// Which engine formats Ruby: `rubyfmt`, `rbcop`'s safe autocorrections, or whichever the project's
/// `.rubocop.yml` calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Formatter {
    /// `rbcop` for a file a `.rubocop.yml` governs, `rubyfmt` for any other.
    #[default]
    Auto,
    /// `rubyfmt` formats every file.
    Rubyfmt,
    /// `rbcop` applies its safe autocorrections to every file.
    Rbcop,
}

impl Formatter {
    /// The values [`FORMATTER_KEY`] accepts, as the error message lists them.
    pub const VALUES: &'static str = "auto, rubyfmt or rbcop";

    /// The formatter named by `value`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "rubyfmt" => Some(Self::Rubyfmt),
            "rbcop" => Some(Self::Rbcop),
            _ => None,
        }
    }

    /// The formatter an options table selects: [`Formatter::Auto`] when it names none.
    ///
    /// # Errors
    ///
    /// A message naming the value that is not a formatter.
    pub fn from_options(options: &toml::Table) -> Result<Self, String> {
        match options.opt_str(FORMATTER_KEY) {
            None => Ok(Self::default()),
            Some(name) => {
                Self::parse(name).ok_or_else(|| format!("unknown {FORMATTER_KEY} `{name}`; use {}", Self::VALUES))
            }
        }
    }

    /// Whether `rbcop` formats `path` (and `rubyfmt` does not).
    #[must_use]
    pub fn rbcop_formats(self, path: &Path) -> bool {
        match self {
            Self::Auto => governing(path).is_some(),
            Self::Rubyfmt => false,
            Self::Rbcop => true,
        }
    }
}

/// A RuboCop config file as found on disk.
#[derive(Debug, Clone)]
pub struct Found {
    /// The governing `.rubocop.yml`.
    pub path: PathBuf,
    /// A digest of the file and every local file it inherits from.
    pub digest: String,
    /// The file and every local file it inherits from, in the order they were read.
    pub files: Vec<PathBuf>,
}

type Memo = HashMap<PathBuf, Option<Arc<Found>>>;

fn memo() -> &'static Mutex<Memo> {
    static MEMO: OnceLock<Mutex<Memo>> = OnceLock::new();
    MEMO.get_or_init(Mutex::default)
}

/// Drops every memoised lookup so the next run rereads `.rubocop.yml` from disk.
pub fn forget() {
    memo().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

/// The `.rubocop.yml` that governs `path`, if any.
#[must_use]
pub fn governing(path: &Path) -> Option<Arc<Found>> {
    let start = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    if let Some(hit) = memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&start)
    {
        return hit.clone();
    }
    let found = find(start.as_path()).map(|config| {
        let mut chain = Chain::default();
        digest_config(&config, &mut chain);
        Arc::new(Found {
            path: config,
            digest: chain.hasher.finalize().to_hex().to_string(),
            files: chain.files,
        })
    });
    memo()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(start)
        .or_insert(found)
        .clone()
}

/// The cache-key salt for linting `path`: a digest of the config that governs it, if any.
#[must_use]
pub fn salt(path: &Path) -> Option<String> {
    governing(path).map(|found| format!("rubocop:{}", found.digest))
}

/// The cache-key salt for formatting `path`: the governing config's digest (`-` without one) and the
/// file's path, since `Exclude` and per-cop path rules decide the output by path and the format cache
/// key otherwise holds only the base name and content. The path is relative to the config's directory,
/// so two checkouts of a repository key alike.
#[must_use]
pub fn format_salt(path: &Path) -> String {
    let Some(found) = governing(path) else {
        return format!("rubocop:-\0{}", crate::run_root::relative(path).display());
    };
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let file = absolute(path);
    let base = found.path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let base = absolute(base.unwrap_or(Path::new(".")));
    let relative = file.strip_prefix(&base).unwrap_or(&file);
    format!("rubocop:{}\0{}", found.digest, relative.display())
}

fn find(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if let Some(candidate) = FILE_NAMES
            .iter()
            .map(|name| dir.join(name))
            .find(|candidate| candidate.is_file())
        {
            return Some(candidate);
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

/// What reading a config and its local `inherit_from` files accumulates.
#[derive(Default)]
struct Chain {
    visited: HashSet<PathBuf>,
    hasher: blake3::Hasher,
    files: Vec<PathBuf>,
}

fn digest_config(path: &Path, chain: &mut Chain) {
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !chain.visited.insert(key) {
        return;
    }
    chain.files.push(path.to_path_buf());
    let bytes = fs::read(path).unwrap_or_default();
    if let Some(name) = path.file_name() {
        chain.hasher.update(name.as_encoded_bytes());
    }
    chain.hasher.update(&bytes);
    let text = String::from_utf8_lossy(&bytes);
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut in_block = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inherit_from:") {
            in_block = rest.trim().is_empty();
            inherit_values(rest.trim(), parent, chain);
            continue;
        }
        if in_block {
            if let Some(item) = trimmed.strip_prefix('-') {
                inherit_values(item.trim(), parent, chain);
            } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                in_block = false;
            }
        }
    }
}

fn inherit_values(value: &str, parent: &Path, chain: &mut Chain) {
    let value = value.split(" #").next().unwrap_or(value).trim();
    if value.is_empty() {
        return;
    }
    if let Some(inner) = value.strip_prefix('[').and_then(|value| value.strip_suffix(']')) {
        for item in inner.split(',') {
            inherit_one(item.trim(), parent, chain);
        }
    } else {
        inherit_one(value, parent, chain);
    }
}

fn inherit_one(raw: &str, parent: &Path, chain: &mut Chain) {
    let value = raw.trim_matches(|ch| ch == '\'' || ch == '"').trim();
    if value.is_empty() || value.starts_with("http://") || value.starts_with("https://") {
        return;
    }
    let entries = if is_glob(value) {
        expand_glob(value)
    } else {
        vec![value.to_owned()]
    };
    for entry in entries {
        let candidate = if Path::new(&entry).is_absolute() {
            PathBuf::from(entry)
        } else {
            parent.join(entry)
        };
        if candidate.is_file() {
            digest_config(&candidate, chain);
        }
    }
}

fn is_glob(value: &str) -> bool {
    value.contains(['*', '{', '[', '?'])
}

/// The files a glob `inherit_from` entry names, sorted, as `rbcop` expands it (`Dir.glob`): matched
/// from the working directory (not the config's), and returned relative to it for a relative pattern.
fn expand_glob(pattern: &str) -> Vec<String> {
    let Ok(glob) = globset::GlobBuilder::new(pattern).literal_separator(true).build() else {
        return Vec::new();
    };
    let matcher = glob.compile_matcher();
    let segments: Vec<&str> = pattern.split('/').collect();
    let literal = segments
        .iter()
        .take_while(|segment| !is_glob(segment))
        .count()
        .min(segments.len() - 1);
    let prefix = segments[..literal].join("/");
    let depth = if pattern.contains("**") {
        usize::MAX
    } else {
        segments.len() - literal
    };
    // `Dir.glob` skips hidden entries unless the pattern asks for them.
    let hidden = segments[literal..].iter().any(|segment| segment.starts_with('.'));
    let cwd = crate::run_root::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = if prefix.is_empty() && pattern.starts_with('/') {
        PathBuf::from("/")
    } else {
        cwd.join(&prefix)
    };
    let mut matches = Vec::new();
    let mut stack = vec![(root, prefix, 0_usize)];
    while let Some((dir, shown, level)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !hidden && name.starts_with('.') {
                continue;
            }
            let joined = if shown.is_empty() && !pattern.starts_with('/') {
                name
            } else {
                format!("{shown}/{name}")
            };
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if level + 1 < depth {
                    stack.push((entry.path(), joined, level + 1));
                }
            } else if matcher.is_match(&joined) {
                matches.push(joined);
            }
        }
    }
    matches.sort();
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_formats_with_rbcop_exactly_where_a_rubocop_config_governs() {
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".git")).unwrap();
        fs::create_dir_all(repo.path().join("with")).unwrap();
        fs::write(repo.path().join("with/.rubocop.yml"), "AllCops:\n  NewCops: enable\n").unwrap();
        forget();
        let governed = repo.path().join("with/a.rb");
        let free = repo.path().join("a.rb");
        assert!(Formatter::Auto.rbcop_formats(&governed));
        assert!(!Formatter::Auto.rbcop_formats(&free));
        assert!(Formatter::Rbcop.rbcop_formats(&free));
        assert!(!Formatter::Rubyfmt.rbcop_formats(&governed));
    }

    #[test]
    fn the_formatter_option_defaults_to_auto_and_rejects_an_unknown_name() {
        let table = |text: &str| text.parse::<toml::Table>().unwrap();
        assert_eq!(Formatter::from_options(&table("")), Ok(Formatter::Auto));
        assert_eq!(
            Formatter::from_options(&table("formatter = \"rbcop\"")),
            Ok(Formatter::Rbcop)
        );
        assert_eq!(
            Formatter::from_options(&table("formatter = \"rubocop\"")),
            Err("unknown formatter `rubocop`; use auto, rubyfmt or rbcop".to_owned())
        );
    }

    #[test]
    fn the_format_salt_tells_paths_apart_and_checkouts_alike() {
        let checkout = || {
            let repo = tempfile::tempdir().unwrap();
            fs::create_dir_all(repo.path().join(".git")).unwrap();
            fs::write(
                repo.path().join(".rubocop.yml"),
                "AllCops:\n  Exclude:\n    - ignored/**\n",
            )
            .unwrap();
            repo
        };
        let (first, second) = (checkout(), checkout());
        forget();
        let lib = format_salt(&first.path().join("lib/a.rb"));
        assert_ne!(lib, format_salt(&first.path().join("ignored/a.rb")));
        assert_eq!(lib, format_salt(&second.path().join("lib/a.rb")));
    }

    #[test]
    fn a_glob_inherit_from_entry_is_part_of_the_chain() {
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".git")).unwrap();
        fs::create_dir_all(repo.path().join("config")).unwrap();
        // Absolute, so the test does not depend on the working directory the glob is matched from.
        let pattern = format!("{}/config/*.yml", repo.path().display()).replace('\\', "/");
        fs::write(repo.path().join(".rubocop.yml"), format!("inherit_from: {pattern}\n")).unwrap();
        let style = repo.path().join("config/style.yml");
        fs::write(&style, "Style/StringLiterals:\n  Enabled: false\n").unwrap();
        forget();
        let found = governing(&repo.path().join("a.rb")).expect("config");
        assert_eq!(found.files, [repo.path().join(".rubocop.yml"), style.clone()]);
        fs::write(&style, "Style/StringLiterals:\n  Enabled: true\n").unwrap();
        forget();
        let edited = governing(&repo.path().join("a.rb")).expect("config again");
        assert_ne!(found.digest, edited.digest);
    }

    #[test]
    fn the_nearest_config_governs_and_inherited_files_salt_the_key() {
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir_all(repo.path().join(".git")).unwrap();
        fs::create_dir_all(repo.path().join("src")).unwrap();
        fs::write(repo.path().join(".rubocop.yml"), "inherit_from: .rubocop_todo.yml\n").unwrap();
        fs::write(
            repo.path().join(".rubocop_todo.yml"),
            "Style/StringLiterals:\n  Enabled: false\n",
        )
        .unwrap();
        fs::write(repo.path().join("src/.rubocop.yml"), "AllCops:\n  NewCops: enable\n").unwrap();
        forget();

        let near = governing(&repo.path().join("src/a.rb")).expect("nested config");
        assert_eq!(near.path, repo.path().join("src/.rubocop.yml"));
        let root = governing(&repo.path().join("a.rb")).expect("root config");
        assert_eq!(root.path, repo.path().join(".rubocop.yml"));
        let before = root.digest.clone();
        fs::write(
            repo.path().join(".rubocop_todo.yml"),
            "Style/StringLiterals:\n  Enabled: true\n",
        )
        .unwrap();
        forget();
        let after = governing(&repo.path().join("a.rb")).expect("root config again");
        assert_ne!(before, after.digest, "editing an inherited config changes the salt");
        assert!(salt(&repo.path().join("src/a.rb")).unwrap().starts_with("rubocop:"));
        assert_eq!(
            root.files,
            [repo.path().join(".rubocop.yml"), repo.path().join(".rubocop_todo.yml")]
        );
    }
}
