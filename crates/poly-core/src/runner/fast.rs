//! The stat-validated fast path and the per-file record that backs it.
//!
//! [`FastPath::resolve`] runs before a file is opened. It answers from the
//! [`StatIndex`] when the file's `stat` and every engine's key equal what was
//! recorded and the record answers for the run's scope, and falls back to a content digest when only the
//! `stat` moved (a `touch`, a checkout that rewrote identical bytes). Anything
//! else is a [`Resolution::Miss`] carrying a [`Probe`]: the slow path reads the
//! file, reuses whichever recorded engine segments are still valid for its
//! bytes, and records the outcome against the `stat` taken **before** it read.
//!
//! What goes into the keys is the whole correctness argument. A **scope** key
//! folds in the cache format, the build identity, the run switches that change
//! a verdict without changing an engine (`[discovery] generated`,
//! `--fix-generated`) and the withdrawal reason if an instruction emptied the
//! plan; a record answers for its writer's scope and for each scope whose run
//! found it right for the same bytes ([`Record::answers`]), so a narrowed run
//! (`--only`) is answered from the full run's record without taking it over. An
//! **engine** key folds in the engine's name, `version()` and
//! serialized args — which already carry the config's options and the engine's
//! [`run_context`] — and, per file, its [`file_context`] and, for a lint run of an
//! engine that declares the hook, its [`lint_cache_salt`]. The salt is computed
//! from the file's content, so a file whose engine declares it is read even when
//! its `stat` is unchanged; every other engine's key costs no read.
//!
//! [`run_context`]: crate::engine::Engine::run_context
//! [`file_context`]: crate::engine::Engine::file_context
//! [`lint_cache_salt`]: crate::engine::Engine::lint_cache_salt

use std::borrow::Cow;

use poly_cache::{
    CacheStore, ContentDigest, FileStat, LocalFastPath, Namespace, PathKey, PlanKey, Record, Segment, SourceLines,
    StatIndex, Verdict,
};
use poly_engine_api::desc::hooks;
use rustc_hash::FxHashMap;
use std::cell::OnceCell;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::discover::DiscoveredFile;
use crate::engine::{Diagnostic, SourceFile};
use crate::language::Language;

use super::plan::{EnginePlan, RunPlan};
use super::skips::{
    FILTERED_LINT_SKIP, NEEDS_FILESYSTEM_SKIP, QUALITY_ONLY_SKIP_SUFFIX, SizeLimits, SkippedFile, Withdrawal,
};
use super::types::LintResult;
use crate::filter::suppressed::SuppressedDiagnostic;

/// How the run's files were resolved, reported once at the end so a test (or a
/// reader with `RUST_LOG=poly_core=debug`) can see whether the fast path worked.
#[derive(Default)]
struct Tally {
    stat_hits: AtomicUsize,
    content_hits: AtomicUsize,
    misses: AtomicUsize,
}

/// What let a recorded verdict stand in for a lint pass.
enum VouchedBy {
    Stat,
    Content,
}

pub(super) struct FastPath<'a> {
    local: &'a LocalFastPath,
    index: &'a StatIndex,
    tally: Tally,
    /// Per config id, each planned language's scope and engines. Nested so a
    /// file is looked up by borrowed `&Language`: a `(usize, Language)` key
    /// would clone the language, and so allocate for `Language::Other`, per file.
    slots: Vec<FxHashMap<Language, Slot<'a>>>,
    limits: &'a SizeLimits,
    replay: Replay,
    /// Whether a record answers only for the plan that wrote it. A fmt record says that the whole
    /// chain left the bytes unchanged, not what each engine did: one that declined the file, or
    /// that a `FormatScope` kept away from it, has a segment like
    /// any other, so a different chain can read nothing from it.
    whole_plan: bool,
}

/// What is fixed for one `(config, language)` pair across the run.
struct Slot<'a> {
    scope: PlanKey,
    engines: &'a [EnginePlan],
    bases: Vec<PlanKey>,
    /// Per engine, whether its key folds in [`Engine::lint_cache_salt`](crate::engine::Engine::lint_cache_salt):
    /// a lint run of an engine that declares the hook.
    salted: Vec<bool>,
}

/// Tags the lint cache salt within an engine key, so it can never stand in for a file context.
const LINT_CACHE_SALT_PART: &str = "lint_cache_salt";

/// Key part of a `quality` segment written by a run that selected the engine by name. Ordinary
/// lint records a file whose grammar is missing, which is no evidence of a check, so the two never
/// share a segment.
const SELECTED_QUALITY_PART: &str = "selected-quality";

/// The file being resolved, read at most once and only when something needs its bytes: a salted
/// engine's key or the content check of a touched file.
struct FileContent<'f> {
    file: &'f DiscoveredFile,
    bytes: OnceCell<Option<Vec<u8>>>,
    source: OnceCell<Option<SourceFile>>,
}

impl<'f> FileContent<'f> {
    fn new(file: &'f DiscoveredFile) -> Self {
        Self {
            file,
            bytes: OnceCell::new(),
            source: OnceCell::new(),
        }
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.bytes
            .get_or_init(|| std::fs::read(&self.file.path).ok())
            .as_deref()
    }

    /// The file as an engine sees it; `None` when it cannot be read as UTF-8 text, which the
    /// per-file path reports or skips on its own.
    fn source(&self) -> Option<&SourceFile> {
        self.source
            .get_or_init(|| {
                let text = std::str::from_utf8(self.bytes()?).ok()?;
                Some(SourceFile {
                    path: self.file.path.clone(),
                    language: self.file.language.clone(),
                    content: Arc::from(text),
                })
            })
            .as_ref()
    }
}

thread_local! {
    /// Scratch for the per-file engine keys, so a stat hit allocates none.
    static KEY_SCRATCH: std::cell::RefCell<Vec<PlanKey>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What a stat hit may replay without opening the file.
#[derive(Clone, Copy)]
pub(super) struct Replay {
    /// Reported findings: not while fixing (the content is needed to apply
    /// them) and not while collecting per-engine debug.
    pub(super) diagnostics: bool,
    /// Any verdict at all: not while collecting debug, which reports per-engine
    /// timing a replay never produced.
    pub(super) verdicts: bool,
}

/// A file the index could not vouch for, with what is needed to record it.
pub(super) struct Probe<'a> {
    path: PathKey,
    stat: FileStat,
    scope: PlanKey,
    keys: Vec<PlanKey>,
    /// The path's record whatever plan wrote it: its segments are reused by engine key, and kept
    /// beside this run's when it is recorded, so a narrowed run (`--only`) evicts nothing.
    prior: Option<Cow<'a, Record>>,
}

/// A record that answers for a file, and where each planned engine's segment sits in it.
pub(super) struct Hit<'a> {
    record: Cow<'a, Record>,
    /// Per planned engine, the index of its segment, when the record was written by another plan
    /// (a narrowed run's record holding the full run's segments, or the reverse); `None` when the
    /// record's own plan was this one, so its leading segments are this plan's in order.
    order: Option<Vec<usize>>,
    /// How many engines the plan has: the record's segments beyond them were retained from other plans.
    planned: usize,
}

impl std::ops::Deref for Hit<'_> {
    type Target = Record;

    fn deref(&self) -> &Record {
        self.record.as_ref()
    }
}

impl Hit<'_> {
    /// The planned engines' segments, in plan order.
    fn segments(&self) -> impl Iterator<Item = &Segment> {
        let positional = self
            .order
            .is_none()
            .then(|| self.record.segments.iter().take(self.planned));
        let mapped = self
            .order
            .iter()
            .flat_map(|order| order.iter().map(|&index| &self.record.segments[index]));
        positional.into_iter().flatten().chain(mapped)
    }
}

pub(super) enum Resolution<'a> {
    Hit(Hit<'a>),
    Miss(Probe<'a>),
    /// The file could not be stat-ed; the slow path will report why.
    Unavailable,
}

impl Resolution<'_> {
    /// The size the fast path already read for this file, so the size-ordered work
    /// queue need not stat it a second time. `None` when the fast path could not stat
    /// it either (the cache is off, or the stat failed), which leaves the queue's own
    /// stat as the fallback.
    pub(super) fn size(&self) -> Option<u64> {
        match self {
            // An untrusted stat records no size: a record written without a stat
            // identity would otherwise claim `u64::MAX` bytes and sort first.
            Self::Hit(hit) => (hit.stat != FileStat::UNTRUSTED).then(|| hit.stat.size()),
            Self::Miss(probe) => Some(probe.size()),
            Self::Unavailable => None,
        }
    }
}

impl<'a> FastPath<'a> {
    /// A fast path for `namespace`, or `None` when the cache is disabled.
    ///
    /// `flags(config_id)` supplies the per-config run switches that change a
    /// verdict without changing any engine.
    pub(super) fn new(
        cache: &'a dyn CacheStore,
        namespace: Namespace,
        plan: &'a RunPlan,
        flags: &dyn Fn(usize) -> u8,
        limits: &'a SizeLimits,
        replay: Replay,
    ) -> Option<Self> {
        if !cache.enabled() {
            return None;
        }
        let local = cache.local()?;
        let mut slots: Vec<FxHashMap<Language, Slot<'a>>> = Vec::new();
        for ((config_id, language), engines) in plan.iter() {
            let mut scope = PlanKey::builder(namespace);
            scope.part([flags(*config_id)]);
            scope.part(language.id());
            scope.part(
                plan.withdrawal(*config_id, language)
                    .map(|withdrawal| withdrawal.reason())
                    .unwrap_or_default(),
            );
            if slots.len() <= *config_id {
                slots.resize_with(*config_id + 1, FxHashMap::default);
            }
            slots[*config_id].insert(
                language.clone(),
                Slot {
                    scope: scope.finish(),
                    engines: engines.as_slice(),
                    bases: engines
                        .iter()
                        .map(|engine| {
                            let key = base_key(namespace, language, engine);
                            if namespace == Namespace::Lint && plan.selected_only() && engine.engine.name() == "quality"
                            {
                                key.extended([SELECTED_QUALITY_PART])
                            } else {
                                key
                            }
                        })
                        .collect(),
                    salted: engines.iter().map(|engine| salted(namespace, engine)).collect(),
                },
            );
        }
        Some(Self {
            local,
            index: local.stat_index(namespace),
            tally: Tally::default(),
            slots,
            limits,
            replay,
            whole_plan: namespace == Namespace::Fmt,
        })
    }

    fn slot(&self, file: &DiscoveredFile) -> Option<&Slot<'a>> {
        self.slots.get(file.config_id)?.get(&file.language)
    }

    /// Fill `out` with each engine's key for `file`: the run-wide base, extended
    /// by the engine's per-file context when it has one and, for a salted engine,
    /// by its lint cache salt.
    ///
    /// The one place a key is made: the index lookup and the record the per-file
    /// path writes both take their keys from here, so they cannot disagree.
    fn engine_keys(slot: &Slot<'_>, file: &DiscoveredFile, content: &FileContent, out: &mut Vec<PlanKey>) {
        out.clear();
        out.extend(
            slot.bases
                .iter()
                .zip(slot.engines)
                .zip(&slot.salted)
                .map(|((base, engine), &salted)| {
                    let key = match engine.engine.file_context(&file.path, &engine.config) {
                        Some(context) => base.extended([context.as_str()]),
                        None => *base,
                    };
                    if !salted {
                        return key;
                    }
                    match content.source().and_then(|src| engine.engine.lint_cache_salt(src)) {
                        Some(salt) => key.extended([LINT_CACHE_SALT_PART, salt.as_str()]),
                        None => key,
                    }
                }),
        );
    }

    /// The stat and keys for `file`, without consulting the index.
    pub(super) fn probe(&self, file: &DiscoveredFile) -> Option<Probe<'a>> {
        let stat = self.local.file_stat(&file.path).ok()?;
        let slot = self.slot(file)?;
        let mut keys = Vec::with_capacity(slot.bases.len());
        Self::engine_keys(slot, file, &FileContent::new(file), &mut keys);
        let path = self.local.path_key(&file.path);
        let prior = self.index.get(&path);
        Some(Probe {
            path,
            stat,
            scope: slot.scope,
            keys,
            prior,
        })
    }

    /// Whether `hit` may stand in for a lint pass. The record's verdict is that of the plan that
    /// last wrote it, whose segments need not be the ones this plan reads (a narrowed run's clean
    /// record keeps the findings of the engines it left out), so the verdict is read from the
    /// planned engines' segments.
    fn may_replay(&self, hit: &Hit) -> bool {
        let verdict = match hit.verdict {
            Verdict::Binary => Verdict::Binary,
            Verdict::Clean | Verdict::Diagnostics => {
                if hit.segments().all(|segment| segment.payload.is_empty()) {
                    Verdict::Clean
                } else {
                    Verdict::Diagnostics
                }
            }
        };
        self.replay.verdicts
            && match verdict {
                Verdict::Binary => true,
                Verdict::Clean => hit.replayable,
                Verdict::Diagnostics => hit.replayable && self.replay.diagnostics,
            }
    }

    pub(super) fn resolve(&self, file: &DiscoveredFile) -> Resolution<'a> {
        let Ok(stat) = self.local.file_stat(&file.path) else {
            return Resolution::Unavailable;
        };
        let Some(slot) = self.slot(file) else {
            return Resolution::Unavailable;
        };
        // A recorded verdict predates the limit it would now exceed; the per-file path skips the file.
        if self
            .limits
            .skip_reason(file.config_id, Some(stat.size()), &file.path)
            .is_some()
        {
            return Resolution::Unavailable;
        }
        let path = self.local.path_key(&file.path);
        let raw = self.index.get(&path);
        let prior = raw.as_ref().filter(|record| record.answers(&slot.scope));
        let content = FileContent::new(file);
        let vouched = KEY_SCRATCH.with_borrow_mut(|keys| {
            Self::engine_keys(slot, file, &content, keys);
            self.vouched_for(&content, path, &stat, prior, keys)
                .ok_or_else(|| keys.clone())
        });
        match vouched {
            Ok((hit, how)) => {
                let counter = match how {
                    VouchedBy::Stat => &self.tally.stat_hits,
                    VouchedBy::Content => &self.tally.content_hits,
                };
                counter.fetch_add(1, Ordering::Relaxed);
                Resolution::Hit(hit)
            }
            Err(keys) => {
                self.tally.misses.fetch_add(1, Ordering::Relaxed);
                Resolution::Miss(Probe {
                    path,
                    stat,
                    scope: slot.scope,
                    keys,
                    prior: raw,
                })
            }
        }
    }

    /// The record that lets `file` be answered without a lint pass, and which
    /// tally line to count it on.
    fn vouched_for(
        &self,
        content: &FileContent,
        path: PathKey,
        stat: &FileStat,
        prior: Option<&Cow<'a, Record>>,
        keys: &[PlanKey],
    ) -> Option<(Hit<'a>, VouchedBy)> {
        let record = prior?.as_ref();
        let order = if record.has_keys(keys) {
            if self.whole_plan && record.segments.len() != keys.len() {
                return None;
            }
            None
        } else if self.whole_plan {
            return None;
        } else {
            Some(
                keys.iter()
                    .map(|key| record.segments.iter().position(|segment| segment.key == *key))
                    .collect::<Option<Vec<usize>>>()?,
            )
        };
        let hit = Hit {
            record: prior?.clone(),
            order,
            planned: keys.len(),
        };
        if !self.may_replay(&hit) {
            return None;
        }
        if record.trusts(stat) {
            return Some((hit, VouchedBy::Stat));
        }
        if record.digest != ContentDigest::of(content.bytes()?) {
            return None;
        }
        self.index.vouch(path, *stat, record.digest);
        Some((hit, VouchedBy::Content))
    }

    /// Report how the run's files were resolved.
    pub(super) fn log_summary(&self, run: &str) {
        tracing::debug!(
            run,
            stat_hits = self.tally.stat_hits.load(Ordering::Relaxed),
            content_hits = self.tally.content_hits.load(Ordering::Relaxed),
            misses = self.tally.misses.load(Ordering::Relaxed),
            "stat index resolution"
        );
    }

    /// The diagnostics a recorded file produced, severity overrides applied, or
    /// `None` if a payload no longer decodes.
    pub(super) fn decode(&self, file: &DiscoveredFile, hit: &Hit) -> Option<Vec<Diagnostic>> {
        let engines = self.slot(file).map_or(&[][..], |slot| slot.engines);
        let mut all = Vec::new();
        for (engine, segment) in engines.iter().zip(hit.segments()) {
            let mut diagnostics = decode_payload(&segment.payload)?;
            if !engine.severity_remap.is_empty() {
                engine.severity_remap.apply(&mut diagnostics);
            }
            all.extend(diagnostics);
        }
        Some(all)
    }

    /// Remember how `probe`'s file, whose bytes digest to `digest`, was judged.
    ///
    /// The digest is the one the per-file pass already computed for those bytes, so recording a
    /// verdict never hashes the file again.
    ///
    /// A fmt record replaces the path's record outright (see `whole_plan`). For lint:
    ///
    /// When the path's record already holds every segment this run produced for these bytes, with
    /// the same output (a narrowed run over a file a full run recorded), it stays as it is,
    /// re-stamped with the new `stat` and confirmed for this run's scope, so the next identical
    /// run is answered from it: replacing it would evict the engines this run left out. Otherwise
    /// the new record keeps the old one's other segments, and the scopes it answered for, for the
    /// same bytes ([`Record::merged`]).
    pub(super) fn record(&self, probe: &Probe, digest: ContentDigest, outcome: Outcome) {
        let Outcome {
            verdict,
            replayable,
            payloads,
            lines,
        } = outcome;
        if !self.whole_plan
            && let Some(prior) = probe.prior.as_deref()
            && prior.digest == digest
            && (prior.verdict == Verdict::Binary) == (verdict == Verdict::Binary)
            && prior.replayable == replayable
            && probe
                .keys
                .iter()
                .zip(payloads.iter().map(Vec::as_slice).chain(std::iter::repeat(&[][..])))
                .all(|(key, payload)| prior.segment(key).is_some_and(|segment| segment.payload == payload))
        {
            if prior.answers(&probe.scope) {
                self.index.vouch(probe.path, probe.stat, digest);
            } else {
                let confirmed = Record {
                    stat: probe.stat,
                    ..prior.clone()
                };
                self.index.put(probe.path, confirmed.confirmed_for(probe.scope));
            }
            return;
        }
        let segments = probe
            .keys
            .iter()
            .zip(payloads.into_iter().chain(std::iter::repeat_with(Vec::new)))
            .map(|(key, payload)| Segment { key: *key, payload })
            .collect();
        let record = Record {
            stat: probe.stat,
            scope: probe.scope,
            confirmed: Vec::new(),
            digest,
            verdict,
            replayable,
            segments,
            lines,
        };
        let record = if self.whole_plan {
            record
        } else {
            record.merged(probe.prior.as_deref())
        };
        self.index.put(probe.path, record);
    }
}

/// What a slow-path run concluded about one file.
pub(super) struct Outcome {
    pub(super) verdict: Verdict,
    pub(super) replayable: bool,
    /// Raw per-engine output in plan order; empty for fmt, where only the
    /// verdict is remembered.
    pub(super) payloads: Vec<Vec<u8>>,
    /// The normalised source lines the findings point at, so a replay stamps their fingerprints
    /// without re-reading the file. Empty for fmt and for a file with nothing to report.
    pub(super) lines: Arc<SourceLines>,
}

impl Outcome {
    pub(super) fn binary() -> Self {
        Self {
            verdict: Verdict::Binary,
            replayable: true,
            payloads: Vec::new(),
            lines: Arc::default(),
        }
    }
}

impl Probe<'_> {
    /// The file's size when it was probed.
    pub(super) fn size(&self) -> u64 {
        self.stat.size()
    }

    /// The recorded output of each engine that is still valid for bytes digesting to
    /// `digest`: the same bytes, produced under the same engine key, by whichever plan
    /// recorded it.
    ///
    /// The caller hashes the content once for the whole per-file pass and passes that
    /// digest here and to [`FastPath::record`], so neither hashes it again.
    pub(super) fn reusable(&self, digest: ContentDigest) -> Vec<Option<&[u8]>> {
        let Some(prior) = self.prior.as_deref() else {
            return Vec::new();
        };
        if prior.digest != digest {
            return Vec::new();
        }
        self.keys
            .iter()
            .map(|key| prior.segment(key).map(|segment| segment.payload.as_slice()))
            .collect()
    }
}

/// Whether `engine`'s key in a `namespace` run folds in its lint cache salt: only in a lint run,
/// and only for an engine that declares the hook, since computing the salt reads the file.
fn salted(namespace: Namespace, engine: &EnginePlan) -> bool {
    namespace == Namespace::Lint && engine.engine.overridden_hooks() & hooks::LINT_CACHE_SALT != 0
}

/// The engine's key for files of `language`. The language is part of it because a segment is reused
/// by key across plans and scopes (see [`Probe::reusable`]), and one engine with one config can judge
/// the same bytes differently as another language.
fn base_key(namespace: Namespace, language: &Language, engine: &EnginePlan) -> PlanKey {
    let mut builder = PlanKey::builder(namespace);
    builder
        .part(language.id())
        .part(engine.engine.name())
        .part(engine.engine.version())
        .part(engine.serialized_args.as_str());
    builder.finish()
}

/// Decode one engine's recorded output; an empty payload is "nothing found".
pub(super) fn decode_payload(payload: &[u8]) -> Option<Vec<Diagnostic>> {
    if payload.is_empty() {
        return Some(Vec::new());
    }
    serde_json::from_slice(payload).ok()
}

/// Encode one engine's raw output for a record; "nothing found" is empty.
pub(super) fn encode_payload(diagnostics: &[Diagnostic]) -> Vec<u8> {
    if diagnostics.is_empty() {
        Vec::new()
    } else {
        serde_json::to_vec(diagnostics).unwrap_or_default()
    }
}

/// Persist the verdicts recorded this run. Failing to is never the run's failure:
/// the next run simply finds fewer records.
pub(super) fn flush_stat_indexes(cache: &dyn CacheStore) {
    let Some(local) = cache.local() else { return };
    if let Err(error) = local.flush_stat_indexes() {
        tracing::warn!("failed to store the stat index: {error:#}");
    }
}

/// What an explicitly selected `quality` engine can do for one file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SelectedQuality {
    /// The run does not name its engines, or `quality` is not among them.
    NotSelected,
    /// Some rule applies to the file, and nothing those rules need is missing.
    Checks,
    /// Some rule applies, but the grammar the structural rules need is unavailable.
    // Only the linked quality engine can tell a partial check apart.
    #[cfg_attr(not(feature = "engine-quality"), allow(dead_code))]
    ChecksPartly,
    /// No rule applies to the file, or none can run.
    Idle,
}

impl SelectedQuality {
    /// Decide for a file about to be linted. Ask before the engines run: a grammar that loads here
    /// stays loaded, so the answer holds for the run that follows.
    pub(super) fn of(plan: &RunPlan, f: &DiscoveredFile, size: usize) -> Self {
        if !plan.selected_only() {
            return Self::NotSelected;
        }
        plan.engines(f.config_id, &f.language)
            .iter()
            .find(|entry| entry.engine.name() == "quality")
            .map_or(Self::NotSelected, |entry| quality_check(entry, f, size))
    }

    /// The answer for a file served from its record. A selected `quality` run records only a
    /// complete check (see [`Self::may_record`]), so the record itself is the evidence, and
    /// replaying it neither loads a grammar nor asks again whether one is available.
    pub(super) fn of_record(plan: &RunPlan, f: &DiscoveredFile) -> Self {
        let selected = plan.selected_only()
            && plan
                .engines(f.config_id, &f.language)
                .iter()
                .any(|entry| entry.engine.name() == "quality");
        if selected { Self::Checks } else { Self::NotSelected }
    }

    /// Whether the verdict may be recorded. An incomplete one must be recomputed: the grammar can
    /// be installed by the next run, which would then replay a check that never happened.
    pub(super) fn may_record(self) -> bool {
        matches!(self, Self::NotSelected | Self::Checks)
    }
}

/// Why a file that was read and found clean still does not count as linted, if
/// it does not.
pub(super) fn lint_skip_reason(
    plan: &RunPlan,
    f: &DiscoveredFile,
    externally_linted: &[Language],
    quality: SelectedQuality,
) -> Option<String> {
    let engine_plans = plan.engines(f.config_id, &f.language);
    // A run over an in-memory tree planned no engine that can read a path only it holds. Say so
    // before "no lint rules": poly does have rules for the language, it just cannot reach a path
    // this run does not have (ADR 0102).
    if plan.fs_withdrawn(f.config_id, &f.language) {
        return Some(NEEDS_FILESYSTEM_SKIP.to_owned());
    }
    // A language nothing holds rules for is not a clean file: the cross-cutting
    // backends still run and can still report findings, but no rule in this run
    // knows the language, so the file must not be counted as linted.
    //
    // `externally_linted` is the caller's declaration that another phase of the
    // *same* run does lint the language (`cargo clippy` over Rust). A linear
    // scan is the right shape here: the list holds one entry per whole-project
    // tool, so it is a handful of comparisons against a slice already in cache —
    // cheaper than the hash it would take to avoid them.
    //
    // A caller who narrowed the run with `--only` gets their own reason
    // instead: nothing linted the file, but "no lint rules for Rust" would
    // blame poly for a restriction the invocation asked for.
    //
    // A component that is absent by policy is different: its files are skipped whatever else
    // covers the language, since the linked `quality` and ast-grep tiers cover most of what a
    // component would have handled and would otherwise hide the missing coverage.
    let withdrawal = plan.withdrawal(f.config_id, &f.language);
    if let Some(Withdrawal::ComponentMissing(reason)) = withdrawal {
        return Some(reason.clone());
    }
    if lints_file(engine_plans, &f.path) || externally_linted.contains(&f.language) {
        return None;
    }
    let missing_tools = plan.missing_tools(f.config_id, &f.language);
    if plan.selected_only() {
        let withdrew_lint = matches!(withdrawal, Some(Withdrawal::Only));
        if matches!(quality, SelectedQuality::Checks | SelectedQuality::ChecksPartly)
            || (withdrew_lint
                && engine_plans.iter().any(|entry| {
                    !declines_file(entry, &f.path)
                        && entry.engine.name() != "quality"
                        && !entry.engine.self_manages_enabled()
                        && !missing_tools.iter().any(|tool| tool.engine_name == entry.engine.name())
                }))
        {
            return None;
        }
        // A named engine that had nothing to check with is charged to the skip budget. The
        // exemption below is for files the selection left without an engine.
        if quality == SelectedQuality::Idle || engine_plans.iter().any(|entry| declines_file(entry, &f.path)) {
            return Some(SkippedFile::no_lint_rules_reason(&f.language));
        }
    }
    Some(match withdrawal {
        Some(Withdrawal::Only) if !missing_tools.is_empty() => SkippedFile::no_lint_rules_reason(&f.language),
        Some(Withdrawal::Skip) if !engine_plans.is_empty() => {
            if quality_models(engine_plans, &f.language) {
                format!("{FILTERED_LINT_SKIP} {QUALITY_ONLY_SKIP_SUFFIX}")
            } else {
                FILTERED_LINT_SKIP.to_owned()
            }
        }
        Some(withdrawal) => withdrawal.reason(),
        None if quality_models(engine_plans, &f.language) => SkippedFile::quality_only_reason(&f.language),
        None => SkippedFile::no_lint_rules_reason(&f.language),
    })
}

/// Whether some planned engine holds lint rules for the language and applies them to this file.
fn lints_file(engine_plans: &[EnginePlan], path: &Path) -> bool {
    engine_plans
        .iter()
        .any(|entry| entry.provides_language_lint && entry.engine.applies_to_path(path))
}

/// Whether a planned engine checks nothing in this file: its own file filter excludes the path, or
/// it holds no rule for the language.
fn declines_file(entry: &EnginePlan, path: &Path) -> bool {
    !entry.engine.applies_to_path(path) || entry.runs_no_rules()
}

#[cfg(feature = "engine-quality")]
pub(super) fn quality_check(entry: &EnginePlan, file: &DiscoveredFile, size: usize) -> SelectedQuality {
    let coverage = crate::engines::quality::file_coverage(&file.path, &file.language, size, &entry.config);
    if !(coverage.text_or_path || coverage.structural) {
        SelectedQuality::Idle
    } else if coverage.grammar_missing {
        SelectedQuality::ChecksPartly
    } else {
        SelectedQuality::Checks
    }
}

#[cfg(not(feature = "engine-quality"))]
pub(super) fn quality_check(_entry: &EnginePlan, _file: &DiscoveredFile, _size: usize) -> SelectedQuality {
    SelectedQuality::Idle
}

/// Whether the `quality` tier ran a structural model over `language` in this plan, so an
/// otherwise uncovered file is "measured but not linted" rather than untouched.
#[cfg(feature = "engine-quality")]
fn quality_models(engine_plans: &[EnginePlan], language: &Language) -> bool {
    engine_plans.iter().any(|plan| {
        plan.engine.name() == "quality"
            && crate::engines::quality::coverage::models_language(
                language,
                &crate::engines::quality::settings::Settings::from_config(&plan.config),
            )
    })
}

/// Without the linked `quality` engine nothing in the plan can have measured the file.
#[cfg(not(feature = "engine-quality"))]
fn quality_models(_engine_plans: &[EnginePlan], _language: &Language) -> bool {
    false
}

/// The result for a file whose findings were replayed from its record.
pub(super) fn replayed_lint_result(
    f: &DiscoveredFile,
    diagnostics: Vec<Diagnostic>,
    suppressed: Vec<SuppressedDiagnostic>,
    skipped: Option<String>,
) -> LintResult {
    LintResult {
        path: f.path.clone(),
        config: f.config_id,
        diagnostics,
        suppressed,
        fix_withheld_generated: false,
        fixed: 0,
        skipped,
        error: None,
        debug: None,
    }
}

pub(super) fn log_fast_path(fast: Option<&FastPath>, run: &str) {
    if let Some(fast) = fast {
        fast.log_summary(run);
    }
}

#[cfg(test)]
mod tests;
