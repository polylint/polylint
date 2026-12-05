//! Stamps the stable `rule_id` and `fingerprint` of every finding of a run (ADR 0087).
//!
//! Engines never compute either: a component that predates the fields sends neither, and a fingerprint
//! computed per engine would not be uniform. The runner stamps them once, after the findings of a file are
//! merged and ordered, from the lines it already holds: the content the per-file path judged, or the
//! source-line table a replayed record stored. Only a file neither path saw (a project check's) is read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use poly_cache::SourceLines;
use poly_engine_api::finding_id::{fingerprint, normalize_line, rule_id};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::Diagnostic;
use crate::Language;
use crate::runner::LintResult;

/// Names of the engines registered for more than one language, linked or served by a component.
///
/// A property of the registry alone, so an id never changes shape with the files of a run. Cross-cutting
/// engines declare no languages and are never in it.
fn multi_language_engines() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut languages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for engine in crate::registered_engines() {
            if engine.capabilities().lint {
                languages
                    .entry(engine.name().to_owned())
                    .or_default()
                    .extend(engine.languages().iter().map(|language| language.id().to_owned()));
            }
        }
        for component in &poly_component_index::index().components {
            for desc in component.engines.iter().filter(|desc| desc.capabilities.lint) {
                languages
                    .entry(desc.name.clone())
                    .or_default()
                    .extend(desc.languages.iter().cloned());
            }
        }
        languages
            .into_iter()
            .filter(|(_, served)| served.len() > 1)
            .map(|(name, _)| name)
            .collect()
    })
}

/// The id of the rule `diagnostic` reports in a file of `language`: the one its engine set, else derived
/// from the engine, the language (only for an engine registered for several) and the code.
fn derive_rule_id(diagnostic: &Diagnostic, language: Option<&str>) -> String {
    if let Some(set) = diagnostic.rule_id.as_deref().filter(|id| !id.is_empty()) {
        return set.to_owned();
    }
    let qualifier = language.filter(|_| multi_language_engines().contains(&diagnostic.engine));
    rule_id(&diagnostic.engine, qualifier, diagnostic.code.as_deref())
}

/// `path` relative to `base`, spelled with `/` and without `.` components.
///
/// A target outside `base` is reached with `..` components rather than its absolute path, so the
/// machine's directory names never enter a fingerprint.
pub(crate) fn slash_path(path: &Path, base: Option<&Path>) -> String {
    let relative = match base {
        Some(base) if path.is_absolute() && base.is_absolute() => path
            .strip_prefix(base)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| relative_to(base, path)),
        // A relative path is already spelled for a machine and a working directory; it is its
        // own fingerprint input as written.
        Some(base) => path
            .strip_prefix(base)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.to_path_buf()),
        None => path.to_path_buf(),
    };
    relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `components` with `.` dropped and every `..` cancelling the normal component before it.
///
/// A `..` with nothing to cancel (at the root, after a prefix, or leading a relative path) is kept: it
/// cannot be resolved without the working directory. Resolving lexically keeps two spellings of one
/// directory from producing two fingerprints for the same file.
fn normalized<'a>(components: &[Component<'a>]) -> Vec<Component<'a>> {
    let mut resolved = Vec::with_capacity(components.len());
    for component in components {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match resolved.last() {
                Some(Component::Normal(_)) => {
                    resolved.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => resolved.push(*component),
            },
            _ => resolved.push(*component),
        }
    }
    resolved
}

/// `path` made relative to `base`, walking up with `..` where they diverge.
///
/// `base` is normalized first so equivalent spellings of one run root (a trailing `..` segment)
/// produce one relative path, and therefore one fingerprint.
fn relative_to(base: &Path, path: &Path) -> std::path::PathBuf {
    let base_components = normalized(&base.components().collect::<Vec<_>>());
    let target: Vec<Component<'_>> = path.components().collect();
    let common = base_components
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = std::path::PathBuf::new();
    for _ in common..base_components.len() {
        relative.push("..");
    }
    for component in &target[common..] {
        relative.push(component.as_os_str());
    }
    relative
}

/// Normalised text of the first line of the diagnostic's span, empty without a span or past the file.
fn span_line_text(diagnostic: &Diagnostic, lines: &[&str]) -> String {
    diagnostic
        .span
        .and_then(|span| usize::try_from(span.start_line).ok()?.checked_sub(1))
        .and_then(|index| lines.get(index))
        .map(|line| normalize_line(line))
        .unwrap_or_default()
}

/// The 1-based line a diagnostic's text comes from; `None` when it has no span or names line zero.
fn span_line(diagnostic: &Diagnostic) -> Option<u32> {
    let line = diagnostic.span.as_ref()?.start_line;
    (line > 0).then_some(line)
}

/// [`span_line_text`] from a recorded table rather than the file.
fn recorded_line_text(diagnostic: &Diagnostic, lines: &SourceLines) -> String {
    span_line(diagnostic)
        .and_then(|line| lines.get(line))
        .unwrap_or_default()
        .to_owned()
}

/// The normalised first lines of `diagnostics`' spans, for a record that will replay this file.
///
/// The text is read from the content the engines just judged, so recording it costs no second
/// read: a warm run replays the same text and stamps the same fingerprints without opening the
/// file. A line past the end of the file is recorded as empty, which is what stamping computes for
/// it, so the table answers for every finding.
pub(crate) fn source_lines(diagnostics: &[Diagnostic], content: &str) -> SourceLines {
    let mut wanted: Vec<u32> = diagnostics.iter().filter_map(span_line).collect();
    if wanted.is_empty() {
        return SourceLines::default();
    }
    wanted.sort_unstable();
    wanted.dedup();
    let lines: Vec<&str> = content.lines().collect();
    SourceLines::new(wanted.into_iter().map(|line| {
        let text = usize::try_from(line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| lines.get(index))
            .map(|line| normalize_line(line))
            .unwrap_or_default();
        (line, text)
    }))
}

/// Whether `lines` can answer for every diagnostic of `diagnostics`.
fn covers(lines: &SourceLines, diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .all(|diagnostic| span_line(diagnostic).is_none_or(|line| lines.get(line).is_some()))
}

/// The source-line tables the files of one run already have, so stamping never re-reads them.
///
/// A file the per-file path linted carries its table from the content the engines saw; a file a
/// record replayed carries the table the recording run stored. Both describe the same bytes, so
/// [`stamp`] computes exactly the fingerprints a fresh read would, and the read goes away.
#[derive(Default)]
pub(crate) struct LineCache {
    entries: Mutex<FxHashMap<PathBuf, Arc<SourceLines>>>,
}

impl LineCache {
    /// Remember that `lines` describes `path`'s current bytes.
    pub(crate) fn insert(&self, path: &Path, lines: Arc<SourceLines>) {
        if lines.is_empty() {
            return;
        }
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.to_path_buf(), lines);
    }

    /// The table for `path`, when this run has one.
    fn get(&self, path: &Path) -> Option<Arc<SourceLines>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .cloned()
    }
}

/// Set `rule_id` and `fingerprint` on every diagnostic of `result`, whose diagnostics are already in
/// report order, so the occurrence index of identical findings follows the source order.
///
/// `root` is the run root (the working directory when `None`); the path in the fingerprint is relative to it.
/// `lines` is the source-line table the run already holds for this file, when it has one.
fn stamp_result(result: &mut LintResult, base: Option<&Path>, lines: Option<&SourceLines>) {
    if result.diagnostics.is_empty() {
        return;
    }
    let path = slash_path(&result.path, base);
    let identities = identities_in(result, &path, lines);
    for (diagnostic, (id, identity)) in result.diagnostics.iter_mut().zip(identities) {
        diagnostic.fingerprint = Some(identity);
        diagnostic.rule_id = Some(id);
    }
}

/// The rule id and fingerprint of every diagnostic of `result`, in report order, with the path in
/// the fingerprint spelled `path`.
///
/// The occurrence ordinal is the number of earlier findings of the same file that share the rule id
/// and the normalised line text, so the first of two identical findings is distinguished from the
/// second. This is the one place that ordinal is assigned; [`stamp`] and the baseline comparison
/// both read it, so a baseline fingerprint and a live one agree for the same base.
///
/// `recorded` is the source-line table of the file's recorded or read content; it answers the same
/// text a read would, so a run that has it does not open the file.
fn identities_in(result: &LintResult, path: &str, recorded: Option<&SourceLines>) -> Vec<(String, String)> {
    let language = Language::from_path(&result.path);
    let recorded = recorded.filter(|lines| covers(lines, &result.diagnostics));
    // A finding with no span hashes the empty line, so a file whose findings all lack one is
    // answered without reading it at all.
    let needs_text = result
        .diagnostics
        .iter()
        .any(|diagnostic| span_line(diagnostic).is_some());
    let content = (recorded.is_none() && needs_text).then(|| {
        std::fs::read(&result.path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .ok()
    });
    let content = content.flatten();
    let lines: Vec<&str> = content
        .as_deref()
        .map(|text| text.lines().collect())
        .unwrap_or_default();
    let mut seen: BTreeMap<(String, String), u32> = BTreeMap::new();
    result
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let id = derive_rule_id(diagnostic, language.as_ref().map(Language::id));
            let text = match recorded {
                Some(table) => recorded_line_text(diagnostic, table),
                None => span_line_text(diagnostic, &lines),
            };
            let counter = seen.entry((id.clone(), text.clone())).or_insert(0);
            let identity = fingerprint(&id, path, &text, *counter);
            *counter += 1;
            (id, identity)
        })
        .collect()
}

/// The `(rule_id, fingerprint)` of every diagnostic of `result`, with the path spelled relative to
/// the absolute directory `base`.
///
/// A baseline file is written and compared through this, so its fingerprints name a file relative
/// to the baseline's own directory rather than the current working directory: the file is the same
/// bytes on every machine, however poly was invoked. The result path is resolved against the
/// working directory first, so a relative path from discovery and an absolute one agree.
///
/// An unreadable file leaves every line text empty, exactly as [`stamp`] does; only the occurrence
/// ordinals of findings without a readable line differ, and those are still deterministic.
pub(crate) fn identities_under(result: &LintResult, base: &Path) -> Vec<(String, String)> {
    let absolute = std::path::absolute(&result.path).unwrap_or_else(|_| result.path.clone());
    identities_in(result, &slash_path(&absolute, Some(base)), None)
}

/// [`stamp_result`] for every result of a run.
///
/// Stamping a finding reads its file for the normalised line text, so a run with many findings
/// would otherwise do one read per file at the end of the run. The files this run already has a
/// line table for — every file it linted, and every file a record replayed — are stamped from it
/// instead, and only the ones it does not (a file a project check reported on without linting it)
/// are read. The results are independent, so they are stamped in parallel; the working directory is
/// resolved once, not once per file.
pub(crate) fn stamp(results: &mut [LintResult], root: Option<&Path>, cache: &LineCache) {
    let cwd = root.is_none().then(std::env::current_dir).and_then(Result::ok);
    let base = root.or(cwd.as_deref());
    stamp_pool().install(|| {
        results.par_iter_mut().for_each(|result| {
            let lines = cache.get(&result.path);
            stamp_result(result, base, lines.as_deref());
        });
    });
}

/// A small pool for the stamp pass.
///
/// Stamping reads each finding's file, so running it on the run's 14 large-stack workers raised a
/// cold run's peak resident set by reading many files at once and by touching worker stacks this
/// pass does not need. Four small-stack threads keep most of the parallel speedup without the
/// memory: the work is page-cached reads and a hash per finding.
fn stamp_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .stack_size(256 * 1024)
            .thread_name(|index| format!("poly-stamp-{index}"))
            .build()
            .expect("the stamp pool is a fixed four-thread pool")
    })
}

#[cfg(test)]
mod tests;
