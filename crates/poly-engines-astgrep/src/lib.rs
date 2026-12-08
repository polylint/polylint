//! Custom-rule lint + autofix engine built on `ast-grep-core`.
//!
//! [`AstGrepEngine`] is a cross-cutting backend (registered after all
//! language-specific engines, similar to `TyposEngine`)
//! that runs two rule sources against every file whose language has matching
//! rules:
//!
//! 1. poly's embedded built-in rule pack ([`pack`]) — on by default, no setup
//!    required.
//! 2. user-authored YAML rules loaded from the configured `[rules] dirs`
//!    directories.
//!
//! The pack is layered *beneath* user rules: a user rule with the same `id`
//! as a pack rule replaces it. See [`pack`] for the pack's own docs (parsing,
//! layering, and the path-exclusion problem for a handful of noisy rules), and
//! [`exclusions`] for the per-rule `ignores:` globs that solve it — collected
//! here, applied by the runner, and overridable from `[per-file-ignores]`.
//!
//! ## Rule format
//!
//! Rules are standard `ast-grep` YAML files.  Each rule specifies a
//! `language:` field that must match a grammar name known to
//! `tree-sitter-language-pack` (e.g. `python`, `go`, `javascript`).  A file
//! may contain multiple rules; multiple files are merged into one rule set.
//!
//! ```yaml
//! id: no-print
//! language: python
//! rule:
//!   pattern: print($MSG)
//! message: "Use logging instead of print"
//! severity: warning
//! fix: "logging.info($MSG)"
//! ```
//!
//! Note: any metavariable referenced in `fix` must be bound by the `pattern`.
//! For languages where a bare expression is not valid at file top level (e.g.
//! Go), use ast-grep's `pattern: { context: ..., selector: ... }` form.
//!
//! ## Rule selection
//!
//! `[lint.astgrep]` accepts poly's uniform rule-selection vocabulary (ADR
//! 0016), same as every other backend: `select` replaces the default active
//! set, `extend_select` adds to it (the way to turn on a rule — built-in or
//! user — that ships `severity: off`), `ignore` removes from it (the way to
//! turn off a rule that is normally on), and `[lint.astgrep.rules.<id>]
//! level` overrides one rule's reported severity. See [`poly_engine_api::rule_config`] for the
//! shared parser and [`resolve_rules`] for how it is applied here.
//!
//! ## Cache key
//!
//! The engine's `version()` returns a static string embedding the
//! `ast-grep-core` crate version and a marker bumped whenever the engine's
//! own output semantics change (including the built-in pack's content).  The
//! user rules-content hash and the pack's on/off state are injected into
//! `EngineConfig.options` (via `Config::build_astgrep_options`) so that
//! editing a rule file, or toggling `[rules] builtin`, propagates through
//! `serialized_args` into the content-hash cache key without requiring
//! `version()` to change dynamically. A run's host-supplied packs
//! ([`poly_config::RulePackSource`], ADR 0105) travel in the same options as
//! `rule_packs` plus a `rule_packs_digest`, so a changed pack invalidates the
//! cache exactly as an edited rule file does.

pub mod exclusions;
mod go_arch;
pub mod language;
pub mod map;
pub mod pack;
mod parse;
pub mod report;
pub mod rules;
pub mod test;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use ast_grep_config::{CombinedScan, RuleConfig, Severity as AsgSeverity};
use serde::Serialize;

use poly_engine_api::config::EngineConfig;
use poly_engine_api::engine::{
    Capabilities, Diagnostic, Engine, FormatOutput, OptionKeys, OptionTable, OptionType, PlanPolicy, Severity,
    SourceFile,
};
use poly_engine_api::host_hooks::HostHook;
use poly_engine_api::language::Language;
use poly_engine_api::options::OptionsExt;
use poly_engine_api::rule_config::RuleSelection;

use go_arch::GoArch;
use language::{TslpLanguage, grammar_for_language_id};
use map::{diff_to_diagnostic, match_to_diagnostic};
use rules::{RuleMap, load_rules};

/// The engines this family registers for `language`: ast-grep is cross-cutting, so every language.
pub fn engines_for(_language: &Language) -> Vec<Box<dyn Engine>> {
    vec![Box::new(AstGrepEngine)]
}

/// Version string embedded in the cache key.  Bump whenever the engine's
/// output semantics change independently of the rule files.  Changes to the
/// rule files themselves invalidate the cache via the `rules_hash` folded into
/// `EngineConfig.options` by `Config::build_astgrep_options`.
///
/// `engine-2` marks two such changes: unbound metavariables in `message:` now
/// render as their literal `$NAME` text instead of silently vanishing (see
/// `map::render_message`), and the built-in pack ([`pack`]) is now merged in —
/// both change what a file with no matching user rule can report.
///
/// `builtin-pack-2` marks a third: the pack's default path exclusions used to
/// be applied *inside* this engine, so the cached payload was already
/// filtered. They are now declared as `ignores:` in each rule's own YAML and
/// applied by the runner alongside `[per-file-ignores]` (see
/// [`exclusions`]), which means this engine now returns the **unfiltered**
/// diagnostics for a path a pack rule excludes. A cache written by the old
/// binary would serve the filtered set as if it were the raw one, and the
/// run's `suppressed` list would then be empty on a file that did suppress.
///
/// `engine-3` marks a fourth: a file's language is now resolved to the grammar
/// that parses it (`language::grammar_for_language_id`) before rules are looked
/// up, so five languages whose poly id is not a grammar name — `jsx`, `jsonc`,
/// `mdx`, `jinja`, `mustache` — reach rules for the first time. A cache written
/// by the old binary holds the empty result those files used to get.
///
/// `builtin-pack-3` marks a fifth: the four Rust test-context helpers moved
/// out of five per-file `utils:` blocks into `builtin/utils.yml` and are now
/// registered as ast-grep *global* utils. The refactor is intended to preserve
/// every rule's matching exactly — the pack's own `*-test.yml` corpora assert
/// that — but "intended" is not a property a cache may rely on: the rules are
/// compiled through a different registration than the cached payload was, so
/// the entry is invalidated rather than trusted.
///
/// `builtin-pack-4` marks a sixth: four Go architecture rules joined the pack
/// (`go-no-init`, `go-no-package-mutable-global`,
/// `go-context-background-outside-main`, `go-forbidden-ambient-call`), all
/// shipped `off`.
///
/// `engine-5` marks a seventh: the configurable Go architecture rules
/// (`go-forbidden-call`, `go-forbidden-import`, `go-layer-violation`, see [`go_arch`]) run
/// after the scan, and a Go file's findings now depend on its `go.mod`.
///
/// `engine-6` marks an eighth: a run may carry host-supplied rule packs
/// ([`poly_config::RulePackSource`], ADR 0105) in its options. A run without
/// one is byte-identical to before, but the engine now reads the `rule_packs`
/// options at all, and the pack digest is part of its cache key.
const ENGINE_VERSION: &str = "ast-grep-core-0.51.3-engine-6+tslp1.29.0+builtin-pack-5";

/// Cross-cutting custom-rule engine backed by ast-grep + TSLP grammars.
///
/// Registered once in `registry::engines_for` (after the language-specific
/// engines and before or with typos), and run for every file that has a
/// grammar supported by `tree-sitter-language-pack` and has at least one
/// matching rule — from the built-in pack, a user rule dir, or both.
pub struct AstGrepEngine;

impl Engine for AstGrepEngine {
    fn overridden_hooks(&self) -> u32 {
        poly_engine_api::desc::hooks::PROVIDES_LANGUAGE
    }

    fn name(&self) -> &'static str {
        "astgrep"
    }

    /// Returns an empty slice: this engine is cross-cutting and runs for every
    /// language (gated at lint time by whether rules exist for that language).
    fn languages(&self) -> &'static [Language] {
        &[]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            format: false,
            fix: true,
            project: false,
        }
    }

    /// Rule selection, and only from the language-agnostic `[lint.astgrep]`
    /// table: `Config::engine_config` builds this backend's options without
    /// consulting `[lint.<lang>.astgrep]` at all, so every key written there is
    /// dead and is reported as such. The rule *sources* live in the top-level
    /// `[rules]` table, not here.
    fn option_keys(&self, table: OptionTable) -> OptionKeys {
        match table {
            OptionTable::CrossCuttingLint => OptionKeys::declared(&[
                ("go_forbidden_calls", OptionType::ARRAY),
                ("go_forbidden_imports", OptionType::ARRAY),
                ("go_layers", OptionType::ARRAY),
            ])
            .with_rule_selection(),
            OptionTable::Lint => OptionKeys::declared(&[]).with_note(
                "ast-grep is configured in the language-agnostic `[lint.astgrep]` table; \
                 a per-language `[lint.<lang>.astgrep]` table is never read.",
            ),
            OptionTable::Format => OptionKeys::declared(&[]),
        }
    }

    fn version(&self) -> &str {
        ENGINE_VERSION
    }

    /// A Go file's architecture findings depend on the module root and path of its `go.mod`.
    fn host_hook(&self) -> HostHook {
        HostHook::GoModLint
    }

    fn lint(&self, src: &SourceFile, cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        let lang_name = grammar_for_language_id(src.language.id());
        let resolved = resolved_for(lang_name, cfg)?;
        let Some(tslp_lang) = resolved.language.clone() else {
            if builtin_pack_enabled(cfg)
                && let Some(reason) = pack::unavailable_reason(lang_name)
            {
                anyhow::bail!("built-in ast-grep rules for '{lang_name}' not run: {reason}");
            }
            return Ok(Vec::new());
        };
        let selection = &resolved.selection;

        // `StrDoc::try_new` owns the parse, and `ast-grep-core` already pools the
        // underlying `tree_sitter::Parser` per thread per language behind it
        // (`PARSER_CACHE` in its `tree_sitter` module), so there is nothing for
        // a pool of poly's own to save here. What `parse::root` saves is the
        // parse itself, when a linked engine already parsed this content.
        let root = match parse::root(&src.content, tslp_lang) {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!(
                    path = %src.path.display(),
                    error = %e,
                    "ast-grep: failed to parse source; skipping custom-rule lint"
                );
                return Ok(Vec::new());
            }
        };

        let mut diagnostics: Vec<Diagnostic> = Vec::new();

        if let Some(scan) = resolved.scan.as_ref() {
            let result = scan.scan(&root, true);

            for (rule, node_match) in &result.diffs {
                diagnostics.push(diff_to_diagnostic(self.name(), rule, node_match, selection));
            }

            for (rule, node_matches) in &result.matches {
                for node_match in node_matches {
                    diagnostics.push(match_to_diagnostic(self.name(), rule, node_match, selection));
                }
            }
        }

        if let Some(arch) = resolved.go_arch.as_ref() {
            diagnostics.extend(arch.check(&root.root(), &src.path, selection));
        }

        Ok(diagnostics)
    }

    fn format(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<FormatOutput> {
        Ok(FormatOutput::Unchanged)
    }

    fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
        Some(self)
    }
}

impl PlanPolicy for AstGrepEngine {
    /// Cross-cutting by registration, but rules are written *per language* —
    /// from the built-in pack, user dirs, or both — so a repo whose only
    /// Kotlin rules are ast-grep rules genuinely has Kotlin lint coverage.
    /// Answered by calling [`resolve_rules`], the exact same lookup
    /// [`Engine::lint`] uses to decide what to scan, rather than the weaker
    /// "some rule source is configured", which would claim coverage of every
    /// language in the repo merely because the (default-on) built-in pack
    /// exists, even for a language the pack has no rules for. The rule maps
    /// backing both sources are cached (user rules by content hash, the pack
    /// forever), so this shares the load the per-file pass is about to do.
    fn provides_language_lint(&self, language: &Language, cfg: &EngineConfig) -> bool {
        // A source that failed is reported by `lint` on every file rather than
        // making the run claim no coverage and skip the file instead.
        cfg.options.opt_str("rule_packs_error").is_some()
            || resolved_for(grammar_for_language_id(language.id()), cfg)
                .is_ok_and(|r| r.scan.is_some() || r.go_arch.is_some())
    }
}

/// One language's resolved rule set under one engine config, built once and
/// shared by every file of that language.
struct Resolved {
    selection: RuleSelection,
    /// The grammar of the first active rule; `None` when no rule is active.
    language: Option<TslpLanguage>,
    /// Prebuilt scan over the active rules; `None` when no rule is active.
    scan: Option<CombinedScan<'static, TslpLanguage>>,
    /// The configured Go architecture rules; `None` for any other language and when none is configured.
    go_arch: Option<Arc<GoArch>>,
}

/// Memo entries kept before the table is dropped and rebuilt; a run uses one
/// config per directory scope, so this is only a guard against unbounded growth.
const RESOLVED_MEMO_CAP: usize = 64;

/// One language under one config fingerprint: the first caller to reach an empty cell loads the
/// rules, and every caller that arrives meanwhile parks on the cell instead of loading (and
/// pinning) a duplicate map of its own.
///
/// The cell holds the rendered failure rather than an `anyhow::Error`, which cannot be cloned:
/// every caller of a broken rule source gets the same `{:#}` text.
type ResolvedCell = Arc<OnceLock<Result<Arc<Resolved>, Arc<str>>>>;

type ResolvedMemo = HashMap<[u8; 32], HashMap<String, ResolvedCell>>;

fn resolved_memo() -> &'static Mutex<ResolvedMemo> {
    static MEMO: OnceLock<Mutex<ResolvedMemo>> = OnceLock::new();
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The memoised [`Resolved`] for `lang_name` under `cfg`, keyed by the config
/// fingerprint (which covers the rules hash, dirs, host-supplied packs and
/// selection keys).
///
/// A config with rule dirs but no `rules_hash` is never memoised: without the
/// hash the fingerprint cannot see an edit to the rule files. A host-supplied
/// pack's content is in the options themselves, so its fingerprint already sees
/// an edit.
fn resolved_for(lang_name: &str, cfg: &EngineConfig) -> anyhow::Result<Arc<Resolved>> {
    if let Some(error) = cfg.options.opt_str("rule_packs_error") {
        anyhow::bail!("the run's ast-grep rule pack source failed: {error}");
    }
    let content_hash = cfg.options.opt_str("rules_hash").unwrap_or("");
    let dirs = dirs_from_options(&cfg.options);
    let memoise = !(content_hash.is_empty() && !dirs.is_empty());
    let Some(key) = memoise.then(|| cfg.fingerprint()) else {
        return build_resolved(lang_name, cfg);
    };
    let cell = {
        let mut memo = resolved_memo().lock().unwrap_or_else(|e| e.into_inner());
        if memo.len() >= RESOLVED_MEMO_CAP && !memo.contains_key(&key) {
            memo.clear();
        }
        Arc::clone(memo.entry(key).or_default().entry(lang_name.to_owned()).or_default())
    };
    // Loaded outside the memo lock, and once: a second file that misses the map while the first is
    // still parsing rules waits on this cell rather than parsing and leaking its own copy.
    match cell.get_or_init(|| build_resolved(lang_name, cfg).map_err(|error| Arc::from(format!("{error:#}")))) {
        Ok(resolved) => Ok(Arc::clone(resolved)),
        Err(message) => Err(anyhow::anyhow!("{message}")),
    }
}

/// Load the rule maps and resolve `lang_name`'s active rules under `cfg`: everything
/// [`resolved_for`] memoises.
fn build_resolved(lang_name: &str, cfg: &EngineConfig) -> anyhow::Result<Arc<Resolved>> {
    let content_hash = cfg.options.opt_str("rules_hash").unwrap_or("");
    let dirs = dirs_from_options(&cfg.options);
    let packs = rules::packs_from_options(&cfg.options)?;
    let dir_map = load_user_rule_map(&dirs, content_hash)?;
    let pack_map = load_pack_rule_map(&packs)?;
    // The scan borrows its rules for as long as it lives in the process-wide
    // memo, so the (already never-evicted) rule maps are pinned for `'static`.
    let user_rules = UserRules {
        dirs: dir_map.map(leak_rule_map),
        packs: pack_map.map(leak_rule_map),
    };
    let (rule_refs, selection) = resolve_rules(lang_name, user_rules, cfg);
    let go_arch = if lang_name == "go" {
        go_arch_for(&cfg.options)?.map(Arc::new)
    } else {
        None
    };
    let language = rule_refs
        .first()
        .map(|r| r.language.clone())
        .or_else(|| go_arch.as_ref().and_then(|_| TslpLanguage::new(lang_name)));
    let scan = (!rule_refs.is_empty()).then(|| CombinedScan::new(rule_refs));
    Ok(Arc::new(Resolved {
        selection,
        language,
        scan,
        go_arch,
    }))
}

/// The Go architecture settings (`go_forbidden_calls`, `go_forbidden_imports`, `go_layers`) of `options`.
///
/// # Errors
/// A malformed entry, with the key and index named; see [`GoArch::from_values`].
fn go_arch_for(options: &toml::Table) -> anyhow::Result<Option<GoArch>> {
    GoArch::from_values(
        options.get("go_forbidden_calls").and_then(toml::Value::as_array),
        options.get("go_forbidden_imports").and_then(toml::Value::as_array),
        options.get("go_layers").and_then(toml::Value::as_array),
    )
    .map_err(|error| anyhow::anyhow!("invalid ast-grep Go architecture config: {error}"))
}

/// Load the directory rule map for `dirs`, or `None` when no `[rules] dirs` are
/// configured.
fn load_user_rule_map(dirs: &[String], content_hash: &str) -> anyhow::Result<Option<std::sync::Arc<RuleMap>>> {
    if dirs.is_empty() {
        return Ok(None);
    }
    Ok(Some(load_rules(dirs, content_hash)?))
}

/// Parse the run's host-supplied packs, or `None` when it has none (ADR 0105).
fn load_pack_rule_map(packs: &[poly_config::RulePack]) -> anyhow::Result<Option<std::sync::Arc<RuleMap>>> {
    if packs.is_empty() {
        return Ok(None);
    }
    Ok(Some(std::sync::Arc::new(rules::load_packs(packs)?)))
}

/// Pin an `Arc<RuleMap>` for the process, for a scan that outlives the call.
fn leak_rule_map(map: std::sync::Arc<RuleMap>) -> &'static RuleMap {
    Box::leak(Box::new(map))
}

/// The user rule layers for one language, highest precedence first: `[rules]
/// dirs`, then the run's host-supplied packs. Both sit above the built-in pack.
#[derive(Clone, Copy, Default)]
struct UserRules<'a> {
    dirs: Option<&'a RuleMap>,
    packs: Option<&'a RuleMap>,
}

impl<'a> UserRules<'a> {
    fn dirs_for(&self, lang_name: &str) -> &'a [RuleConfig<TslpLanguage>] {
        self.dirs.and_then(|map| map.get(lang_name)).map_or(&[], Vec::as_slice)
    }

    fn packs_for(&self, lang_name: &str) -> &'a [RuleConfig<TslpLanguage>] {
        self.packs.and_then(|map| map.get(lang_name)).map_or(&[], Vec::as_slice)
    }

    /// A directory rule wins over a source rule of the same id, as it wins over
    /// a built-in one; source rules keep their own duplicates, like directories.
    fn by_precedence(&self, lang_name: &str) -> Vec<&'a RuleConfig<TslpLanguage>> {
        let dir_rules = self.dirs_for(lang_name);
        let dir_ids: HashSet<&str> = dir_rules.iter().map(|rule| rule.id.as_str()).collect();
        let mut rules: Vec<&'a RuleConfig<TslpLanguage>> = self
            .packs_for(lang_name)
            .iter()
            .filter(|rule| !dir_ids.contains(rule.id.as_str()))
            .collect();
        rules.extend(dir_rules.iter());
        rules
    }

    /// Every id the user layers declare for `lang_name` — the ids that displace
    /// a built-in pack rule, and that [`list_rules`] reports as user rules.
    fn ids(&self, lang_name: &str) -> HashSet<&'a str> {
        self.packs_for(lang_name)
            .iter()
            .chain(self.dirs_for(lang_name).iter())
            .map(|rule| rule.id.as_str())
            .collect()
    }

    fn languages(&self) -> BTreeSet<&'a str> {
        self.dirs
            .into_iter()
            .flat_map(RuleMap::keys)
            .chain(self.packs.into_iter().flat_map(RuleMap::keys))
            .map(String::as_str)
            .collect()
    }
}

/// Whether `[rules] builtin` (`Config::build_astgrep_options`'s
/// `builtin_pack_enabled`) is set. Defaults to `true` when absent — matching
/// `poly_config::RulesConfig`'s own default — so an `EngineConfig` built
/// without going through `Config` (as in unit tests) still gets the pack
/// unless a test opts out explicitly.
pub(crate) fn builtin_pack_enabled(cfg: &EngineConfig) -> bool {
    cfg.options.opt_bool("builtin_pack_enabled").unwrap_or(true)
}

/// Resolve the active rule set for one language: built-in pack rules (when
/// enabled) with any user rule of the same `id` substituted in, filtered down
/// to the ids `[lint.astgrep]` `select` / `extend_select` / `ignore` leaves
/// active. Shared by [`Engine::lint`] and [`PlanPolicy::provides_language_lint`]
/// so "does this language have lint coverage" answers exactly the rules
/// `lint` is about to run.
fn resolve_rules<'a>(
    lang_name: &str,
    user_rules: UserRules<'a>,
    cfg: &EngineConfig,
) -> (Vec<&'a RuleConfig<TslpLanguage>>, RuleSelection) {
    let mut merged = merge_rules(lang_name, user_rules, cfg);
    let selection = RuleSelection::from_options(cfg);
    let keep = active_rule_ids(&merged, &selection);
    merged.retain(|r| keep.contains(r.id.as_str()));
    (merged, selection)
}

/// The merged, *unfiltered* rule set for one language: built-in pack rules
/// (when enabled) with any user rule of the same `id` substituted in.
///
/// Split out of [`resolve_rules`] so [`list_rules`] can report the rules
/// `select` / `extend_select` / `ignore` turned **off** — which
/// [`resolve_rules`] has already dropped — without restating the merge.
fn merge_rules<'a>(
    lang_name: &str,
    user_rules: UserRules<'a>,
    cfg: &EngineConfig,
) -> Vec<&'a RuleConfig<TslpLanguage>> {
    let user_ids = user_rules.ids(lang_name);

    let mut merged: Vec<&'a RuleConfig<TslpLanguage>> = Vec::new();
    if builtin_pack_enabled(cfg)
        && let Some(pack_rules) = pack::builtin_pack().get(lang_name)
    {
        // The pack fills gaps in a repo's own rules; it does not override
        // them, so a user rule sharing a pack rule's id wins outright.
        merged.extend(pack_rules.iter().filter(|r| !user_ids.contains(r.id.as_str())));
    }
    merged.extend(user_rules.by_precedence(lang_name));
    merged
}

/// The set of rule ids that should participate in the scan: every rule whose
/// own YAML declares a severity other than `Off`, minus/plus the
/// `select` / `extend_select` / `ignore` overrides.
///
/// `select` (non-empty) *replaces* the default set outright; `extend_select`
/// adds to whichever set resulted (the way to opt into an `Off` rule);
/// `ignore` removes from it (the way to opt out of an otherwise-active rule).
/// Mirrors `engines::dotenv::skip_checks_from_selection`'s inclusion/exclusion
/// shape, adapted to an id-keyed set instead of a fixed enum.
fn active_rule_ids(rules: &[&RuleConfig<TslpLanguage>], selection: &RuleSelection) -> HashSet<String> {
    let mut keep: HashSet<String> = if selection.select.is_empty() {
        rules
            .iter()
            .filter(|r| !matches!(r.severity, AsgSeverity::Off))
            .map(|r| r.id.clone())
            .collect()
    } else {
        selection.select.iter().cloned().collect()
    };
    for id in &selection.extend_select {
        keep.insert(id.clone());
    }
    for id in &selection.ignore {
        keep.remove(id);
    }
    keep
}

/// Where a listed rule came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleSource {
    /// A rule from poly's built-in pack ([`pack`]), embedded in the binary.
    Builtin,
    /// A user-authored rule loaded from a `[rules] dirs` directory or a
    /// host-supplied rule pack (ADR 0105).
    User,
}

impl RuleSource {
    /// Lowercase name (`builtin` / `user`), matching the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
        }
    }
}

/// One rule as the engine would resolve it for a given config — the row behind
/// `poly rules list` and the MCP `rules` tool.
#[derive(Debug, Clone, Serialize)]
pub struct RuleListing {
    /// The rule's `id`, as reported in a diagnostic's `code`.
    pub id: String,
    /// The language name the rule targets (`rust`, `swift`, …).
    pub language: String,
    /// Built-in pack rule, or user-authored rule.
    pub source: RuleSource,
    /// The severity the rule's own YAML declares: `error`, `warning`, `info`,
    /// `hint`, or `off` for a rule that ships opt-in.
    pub default_severity: &'static str,
    /// The severity a finding is reported at under this config, or `off` when
    /// the rule does not run at all.
    pub severity: &'static str,
    /// Whether the rule participates in a scan under this config.
    pub enabled: bool,
}

/// Every ast-grep rule this config resolves to, built-in pack and user rules
/// alike, whether or not each one is currently active.
///
/// The merge is `merge_rules` and the on/off decision is `active_rule_ids` —
/// the exact functions `resolve_rules` uses — so a listing cannot drift from
/// what [`Engine::lint`] runs. `dirs` are the user rule directories (the CLI
/// lets a caller override `[rules] dirs`), and `cfg` supplies `[rules] builtin`
/// plus the `[lint.astgrep]` selection keys.
pub fn list_rules(dirs: &[String], cfg: &EngineConfig) -> anyhow::Result<Vec<RuleListing>> {
    if let Some(error) = cfg.options.opt_str("rule_packs_error") {
        anyhow::bail!("the run's ast-grep rule pack source failed: {error}");
    }
    let packs = rules::packs_from_options(&cfg.options)?;
    let dir_map = load_user_rule_map(dirs, &rules::rules_hash(dirs))?;
    let pack_map = load_pack_rule_map(&packs)?;
    let user_rules = UserRules {
        dirs: dir_map.as_deref(),
        packs: pack_map.as_deref(),
    };

    let mut languages: BTreeSet<&str> = BTreeSet::new();
    if builtin_pack_enabled(cfg) {
        languages.extend(pack::builtin_pack().keys().map(String::as_str));
    }
    languages.extend(user_rules.languages());

    let selection = RuleSelection::from_options(cfg);
    let mut listings = Vec::new();
    for language in languages {
        let merged = merge_rules(language, user_rules, cfg);
        let active = active_rule_ids(&merged, &selection);
        let user_ids = user_rules.ids(language);
        for rule in merged {
            let enabled = active.contains(rule.id.as_str());
            listings.push(RuleListing {
                id: rule.id.clone(),
                language: language.to_string(),
                source: if user_ids.contains(rule.id.as_str()) {
                    RuleSource::User
                } else {
                    RuleSource::Builtin
                },
                default_severity: declared_severity_name(&rule.severity),
                severity: effective_severity_name(rule, &selection, enabled),
                enabled,
            });
        }
    }
    listings.sort_by(|a, b| (&a.language, &a.id).cmp(&(&b.language, &b.id)));
    Ok(listings)
}

/// A rule's own declared severity as a lowercase name — `off` included, which
/// is why this is not [`Severity`] (poly's `Severity` has no "off" state; an
/// off rule simply never reports).
fn declared_severity_name(severity: &AsgSeverity) -> &'static str {
    match severity {
        AsgSeverity::Error => "error",
        AsgSeverity::Warning => "warning",
        AsgSeverity::Info => "info",
        AsgSeverity::Hint => "hint",
        AsgSeverity::Off => "off",
    }
}

/// A poly [`Severity`] as a lowercase name, matching its serde representation.
fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "hint",
    }
}

/// The severity a finding from `rule` would carry under `selection`, or `off`
/// when the rule is not active.
///
/// Mirrors `map::resolve_severity`, which is the authority for what a real
/// diagnostic gets: an explicit `[lint.astgrep.rules.<id>] level` wins, and a
/// rule declared `off` that was nonetheless selected reports at `warning`. The
/// `listing_severity_matches_the_reported_diagnostic` test pins the two
/// together so this cannot drift.
fn effective_severity_name(rule: &RuleConfig<TslpLanguage>, selection: &RuleSelection, enabled: bool) -> &'static str {
    if !enabled {
        return "off";
    }
    if let Some(level) = selection.rules.get(&rule.id).and_then(|opts| opts.level) {
        return severity_name(level);
    }
    if matches!(rule.severity, AsgSeverity::Off) {
        return "warning";
    }
    declared_severity_name(&rule.severity)
}

/// Read `rules_dirs` string array from the engine's `options` table.
fn dirs_from_options(options: &toml::Table) -> Vec<String> {
    options.opt_string_list("rules_dirs")
}

#[cfg(test)]
mod tests;
