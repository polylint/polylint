//! `quality`: cross-cutting code-quality metric engine (ADR 0027).
//!
//! Modelled on [`crate::engines::uncomment`]: `languages() == &[]`, so the
//! registry appends it to every language, and each rule's own on/off state
//! (plus the per-language deferral table in [`family`]) decides what
//! actually fires — not the registry.
//!
//! # Rules
//!
//! | Code | Default | On by default? |
//! |---|---|---|
//! | `file-too-long` | 1000 lines | yes |
//! | `function-too-long` | 80 lines | yes |
//! | `type-too-long` | 300 lines | yes |
//! | `too-many-parameters` | 6 | yes (deferred for Python, PHP) |
//! | `nesting-too-deep` | 4 | yes (deferred for JS/TS, PHP) |
//! | `cyclomatic-complexity` | 20 | yes (deferred for Python, PHP) |
//! | `lazy-ignore` | — | yes (Rust `#[allow(..)]` deferred to the pack) |
//! | `magic-number` | allow `-1,0,1,2,10,100` | **no** (opt-in) |
//! | `law-of-demeter` | depth 3 | **no** (opt-in) |
//! | `uncollected-test-file` | runner defaults | Python, Go, Ruby only (see [`test_files`]) |
//!
//! See [`family`] for the full deferral-table derivation.
//!
//! # Honest degradation
//!
//! `file-too-long` and `lazy-ignore` are pure text scans and work for every
//! language; `uncollected-test-file` reads only the path. The structural rules (`function-too-long`, `type-too-long`,
//! `too-many-parameters`, `nesting-too-deep`, `cyclomatic-complexity`,
//! `magic-number`, `law-of-demeter`) need a parse tree: they run only for a
//! grammar `tree-sitter-language-pack` can load, and the two per-grammar
//! rule families degrade independently and honestly when their own table
//! has no entry for a grammar, rather than guessing:
//!
//! - `function-too-long`/`type-too-long`/`too-many-parameters` need
//!   [`definitions::has_query`] — a Tags (or built-in) query for the
//!   grammar. See `definitions` module docs for exactly which languages
//!   that covers and the quirks handled per language.
//! - `nesting-too-deep`/`cyclomatic-complexity` need
//!   [`kinds::has_table`] — a node-kind construct table, verified for
//!   Python, Rust, Go, JavaScript, TypeScript, TSX, Java, Kotlin, C, C++,
//!   C#, and Ruby. Every other grammar simply does not get these two rules
//!   rather than risk a silently wrong structural number (the C
//!   `function_declarator` trap this tier must avoid).
//!
//! Degrading honestly at the rule level also has to be reported honestly at
//! the run level: a language left with nothing but the line count and the
//! marker scan is not a language this engine lints. Even a fully modelled
//! language is not lint coverage (ADR 0053): metrics are not correctness, so
//! [`PlanPolicy::provides_language_lint`] is always `false` here. See [`coverage`].

pub mod complexity;
pub mod coverage;
pub mod definitions;
pub mod demeter;
pub mod family;
pub mod kinds;
pub mod lazy_ignore;
pub mod magic_number;
mod measure;
mod metrics;
pub mod nesting;
mod scan;
pub mod settings;
mod symbol;
pub mod test_files;
mod walk;

use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::path::Path;
use tree_sitter::Parser;
use tree_sitter_language_pack::detect_language;

use crate::config::EngineConfig;
use crate::engine::{Capabilities, Diagnostic, Engine, OptionKeys, OptionTable, PlanPolicy, SourceFile};
use crate::engines::line_index::LineIndex;
use crate::language::Language;
use family::Rule;
use kinds::KindTable;
pub use measure::{ANONYMOUS, Measured, SymbolKind, SymbolMetrics, measure, measure_version};
use settings::Settings;

/// Cache-key version. Bump whenever `tree-sitter-language-pack` is upgraded
/// (grammars can change) or this engine's own detection/threshold logic
/// changes in a way that alters output.
const QUALITY_VERSION: &str = "quality-9+parse-limit+tslp2.4.0+no-rust-allow+max-in-title+no-prose-lazy-ignore+uncollected-test-file+cols1+measured-metadata";

/// A grammar's pooled parser and its kind-class table, both built once per thread,
/// and the grammar itself, which keys the lint pass's shared tree (ADR 0057).
struct GrammarState {
    parser: Parser,
    kinds: KindTable,
    language: tree_sitter::Language,
}

thread_local! {
    /// Per-thread parser pool keyed by grammar name, shared by every
    /// structural sub-rule (definitions, nesting, complexity, magic-number,
    /// law-of-demeter) so a file is parsed exactly once per lint pass rather
    /// than once per rule.
    static PARSERS: RefCell<FxHashMap<String, GrammarState>> = RefCell::new(FxHashMap::default());
}

/// Cross-cutting code-quality metric engine. See the module docs.
pub struct QualityEngine;

impl Engine for QualityEngine {
    fn name(&self) -> &'static str {
        "quality"
    }

    fn languages(&self) -> &'static [Language] {
        &[]
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            format: false,
            fix: false,
            project: false,
        }
    }

    /// The per-rule toggles and thresholds, taken from the one list
    /// `Config::build_quality_options` merges (see
    /// [`settings::BOOL_OPTION_KEYS`]). The same set applies to the
    /// language-agnostic `[lint.quality]` table and to the per-language
    /// `[lint.<lang>.quality]` override.
    fn option_keys(&self, table: OptionTable) -> OptionKeys {
        match table {
            OptionTable::Lint | OptionTable::CrossCuttingLint => OptionKeys::declared(&settings::OPTION_KEYS),
            OptionTable::Format => OptionKeys::declared(&[]),
        }
    }

    fn overridden_hooks(&self) -> u32 {
        poly_engine_api::desc::hooks::PROVIDES_LANGUAGE
    }

    fn version(&self) -> &str {
        QUALITY_VERSION
    }

    fn lint(&self, src: &SourceFile, cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        let settings = Settings::from_config(cfg);
        if !settings.enabled {
            return Ok(Vec::new());
        }

        let mut diagnostics = Vec::new();

        if settings.file_too_long.enabled {
            metrics::check_file_too_long(src, settings.file_too_long.threshold, &mut diagnostics);
        }
        if settings.lazy_ignore && lazy_ignore::applies_to(&src.language) {
            diagnostics.extend(lazy_ignore::scan(&src.content));
        }
        diagnostics.extend(test_files::check(
            poly_engine_api::run_root::relative(&src.path),
            &src.language,
            &settings.test_files,
        )?);

        if let Some(grammar) = structural_grammar(&src.path, &src.language, src.content.len(), &settings) {
            run_structural_rules(&grammar, src, &settings, &mut diagnostics);
        }

        Ok(diagnostics)
    }

    fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
        Some(self)
    }
}

impl PlanPolicy for QualityEngine {
    /// Never claims coverage: size and complexity metrics say nothing about
    /// correctness (ADR 0053, amending ADR 0027), so a file only this engine
    /// models must not count as linted. The findings are still reported;
    /// [`coverage::models_language`] lets the runner name the situation in the
    /// skip reason.
    fn provides_language_lint(&self, _language: &Language, _cfg: &EngineConfig) -> bool {
        false
    }
}

/// Resolve the language-pack grammar name for `src`, mirroring
/// `engines/treesitter/mod.rs::grammar_name`: prefer the pack's own
/// path-based detection (so `.jsx` resolves to the `javascript` grammar,
/// which has no separate grammar of its own — confirmed empirically), then
/// fall back to [`coverage::grammar_for`], which maps a [`Language`] (the
/// tier-1 variants and the [`Language::Other`] tail alike) to the same
/// grammar name [`PlanPolicy::provides_language_lint`] answers for — so the
/// grammar a file is parsed with and the grammar coverage was claimed for
/// can never disagree.
fn grammar_name(path: &Path, language: &Language) -> String {
    if matches!(language, Language::Other(name) if name == crate::language::PROGUARD) {
        return crate::language::PROGUARD.to_owned();
    }
    detect_language(&path.to_string_lossy()).map_or_else(|| coverage::grammar_for(language).to_owned(), str::to_owned)
}

/// Whether any enabled structural rule can say something about `grammar`.
///
/// A grammar with neither a definitions query nor a construct table (XML, HTML,
/// SQL, …) yields nothing from the default rules, so parsing it, which for a
/// large file is the most expensive thing the engine does, is pure waste. The
/// opt-in grammar-generic rules (`magic-number`, `law-of-demeter`) walk any tree
/// and keep the parse alive when switched on.
fn needs_parse_tree(grammar: &str, language: &Language, settings: &Settings) -> bool {
    settings.magic_number
        || settings.law_of_demeter
        || coverage::has_applicable_structural_rule(grammar, language, settings)
}

fn structural_grammar(path: &Path, language: &Language, size: usize, settings: &Settings) -> Option<String> {
    if !settings.allows_parse(size) {
        return None;
    }
    let grammar = grammar_name(path, language);
    needs_parse_tree(&grammar, language, settings).then_some(grammar)
}

#[derive(Default)]
pub(crate) struct FileCoverage {
    pub(crate) text_or_path: bool,
    pub(crate) structural: bool,
    /// An enabled structural rule models this file's grammar, and the grammar did not load.
    pub(crate) grammar_missing: bool,
}

/// What an explicitly requested quality check can inspect in this file.
pub(crate) fn file_coverage(path: &Path, language: &Language, size: usize, cfg: &EngineConfig) -> FileCoverage {
    let settings = Settings::from_config(cfg);
    if !settings.enabled {
        return FileCoverage::default();
    }
    let text_or_path = (settings.file_too_long.enabled && metrics::file_length_applies(language))
        || (settings.lazy_ignore && lazy_ignore::applies_to(language))
        || test_files::classify(
            poly_engine_api::run_root::relative(path),
            language,
            &settings.test_files,
        )
        .is_ok_and(|verdict| !matches!(verdict, test_files::Verdict::Disabled | test_files::Verdict::NotATest));
    let structural = structural_grammar(path, language, size, &settings)
        .is_some_and(|grammar| PARSERS.with_borrow_mut(|pool| grammar_state(pool, &grammar).is_some()));
    // `structural_grammar` compiles the definitions query, so a grammar that did not load reads as
    // one without rules there. The static tables still know that it has some.
    let grammar_missing =
        !structural && settings.allows_parse(size) && coverage::has_structural_rule(language, &settings) && {
            let grammar = grammar_name(path, language);
            (definitions::has_query(&grammar) || kinds::has_table(&grammar))
                && poly_grammar::try_language(&grammar).is_err()
        };
    FileCoverage {
        text_or_path,
        structural,
        grammar_missing,
    }
}

/// This thread's pooled state for `grammar`, built on first use; `None` when the
/// grammar cannot be loaded.
fn grammar_state<'p>(pool: &'p mut FxHashMap<String, GrammarState>, grammar: &str) -> Option<&'p mut GrammarState> {
    if !pool.contains_key(grammar) {
        let language = crate::engines::grammar::language(grammar)?;
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let kinds = KindTable::build(grammar, &language);
        pool.insert(
            grammar.to_owned(),
            GrammarState {
                parser,
                kinds,
                language,
            },
        );
    }
    pool.get_mut(grammar)
}

/// Parse `src` once (via the pooled parser for `grammar`) and hand `body` the tree's root and the
/// grammar's kind table; `None` when the grammar cannot be loaded or the source does not parse.
fn with_parsed<R>(
    grammar: &str,
    src: &SourceFile,
    body: impl FnOnce(tree_sitter::Node<'_>, &KindTable) -> R,
) -> Option<R> {
    PARSERS.with(|cell| {
        let mut pool = cell.borrow_mut();
        let state = grammar_state(&mut pool, grammar)?;
        // Another linked engine in this lint pass (ast-grep) may already hold the tree.
        let parser = &mut state.parser;
        let tree = crate::engines::grammar::shared_tree(&src.content, &state.language, || {
            let _serial = crate::engines::grammar::serial_parse(grammar);
            parser.parse(src.content.as_bytes(), None)
        })?;
        Some(body(tree.root_node(), &state.kinds))
    })
}

/// Parse `src` once and run every structural rule against the resulting tree, degrading honestly
/// per rule per the module docs when the grammar has no query/table for it.
fn run_structural_rules(grammar: &str, src: &SourceFile, settings: &Settings, diagnostics: &mut Vec<Diagnostic>) {
    with_parsed(grammar, src, |root, kind_table| {
        let source = src.content.as_bytes();

        metrics::check_definitions(grammar, root, &src.content, &src.language, settings, diagnostics);

        let nesting = settings.nesting_too_deep.enabled && !family::is_deferred(Rule::NestingTooDeep, &src.language);
        let complexity =
            settings.cyclomatic_complexity.enabled && !family::is_deferred(Rule::CyclomaticComplexity, &src.language);
        if (nesting || complexity) && kinds::has_table(grammar) {
            let index = LineIndex::new(&src.content);
            let (nesting_findings, complexity_findings) = scan::nesting_and_complexity(
                kind_table,
                grammar,
                root,
                nesting.then(|| usize_threshold(settings.nesting_too_deep.threshold)),
                complexity.then(|| usize_threshold(settings.cyclomatic_complexity.threshold)),
            );
            for finding in &nesting_findings {
                diagnostics.push(metrics::nesting_diagnostic(
                    finding,
                    &index,
                    &src.content,
                    settings.nesting_too_deep.threshold,
                ));
            }
            for finding in &complexity_findings {
                diagnostics.push(metrics::complexity_diagnostic(
                    finding,
                    &index,
                    &src.content,
                    settings.cyclomatic_complexity.threshold,
                ));
            }
        }
        if settings.magic_number {
            diagnostics.extend(magic_number::scan_with(
                kind_table,
                root,
                source,
                &settings.magic_number_allow,
            ));
        }
        if settings.law_of_demeter {
            diagnostics.extend(demeter::scan_with(
                kind_table,
                root,
                &LineIndex::new(&src.content),
                usize_threshold(settings.law_of_demeter_depth),
            ));
        }
    });
}

/// Clamp a configured threshold to a non-negative `usize`. A negative or
/// zero threshold from a hostile/typo'd config degrades to "flag
/// everything" rather than panicking on the cast.
fn usize_threshold(value: i64) -> usize {
    usize::try_from(value).unwrap_or(0)
}

#[cfg(test)]
mod equivalence;
#[cfg(test)]
mod measure_tests;
#[cfg(test)]
mod tests;
