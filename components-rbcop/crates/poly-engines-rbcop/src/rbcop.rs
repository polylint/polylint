//! Ruby linter backend wrapping the in-process `rbcop` crate (RuboCop-compatible, Prism-based).
//!
//! # Fixes
//!
//! Linting runs with the config's recorded edits on, so each correctable offense carries its
//! correction as byte ranges of the text the cops saw. A correction becomes a [`Fix`] whose
//! applicability is the least autocorrect mode that applies it (`-a` is [`Applicability::Safe`],
//! `-A` only is [`Applicability::Unsafe`]). The ranges index rbcop's UTF-8, LF-normalised text, so a
//! file whose bytes differ from it (CRLF, invalid UTF-8) is reported without fixes.
//!
//! # Warnings
//!
//! `Config::warnings` (once per config, `config-warning`) and the per-file `Report::warnings`
//! (`file-warning`) are reported as warning diagnostics beside the offenses.
//!
//! # Severity and the fail level
//!
//! RuboCop exits 1 for any offense at or above `--fail-level` (default `refactor`, so convention
//! and refactor offenses fail). rbcop reports an offense at or above the `fail_level` option as
//! an error and a lower one as a warning, so `poly lint`'s default `--fail-on error` matches
//! RuboCop's exit status. `[lint.ruby.rbcop] fail_level` takes RuboCop's severity names
//! (`refactor` by default, `convention`, `warning`, `error`, `fatal`; `info` makes every offense
//! fail); `fail_level = "warning"` keeps convention and refactor offenses non-fatal.
//!
//! # Configuration
//!
//! The nearest `.rubocop.yml` above the linted file is honoured, with its local `inherit_from`
//! chain. The host salts the lint cache key with that config's digest
//! (`HostHook::RubocopConfig`, [`rubocop_config`]), and `AllCops: Exclude` entries are honoured
//! before linting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use poly_engine_api::config::EngineConfig;
use poly_engine_api::engine::{
    Applicability, Capabilities, Diagnostic, Edit, Engine, Fix, OptionKeys, OptionTable, OptionType, RuleCatalog,
    RuleDescriptor, Severity, SourceFile, Span,
};
use poly_engine_api::host_hooks::{HostHook, rubocop_config};
use poly_engine_api::language::Language;
use poly_engine_api::line_index::LineIndex;
use poly_engine_api::options::OptionsExt;
use rbcop::{Config, Mode, Offense, Severity as RbcopSeverity};

/// Cache-key version: the rbcop crate version plus a marker for this backend's mapping.
const VERSION: &str = "rbcop-0.4.2+lint4";

static LANGUAGES: &[Language] = &[Language::Ruby];

#[derive(Clone)]
struct LoadedConfig {
    config: Config,
    warnings: Vec<String>,
}

type ConfigCache = Mutex<HashMap<PathBuf, (Option<String>, Result<LoadedConfig, String>)>>;

/// Loaded configs keyed by config path, with the digest they were loaded at so an edited config
/// is reread. Empty path is the no-config default.
static CONFIGS: LazyLock<ConfigCache> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn config_for(path: &Path) -> Result<LoadedConfig, String> {
    let (key, digest) = match rubocop_config::governing(path) {
        Some(found) => (found.path.clone(), Some(found.digest.clone())),
        None => (PathBuf::new(), None),
    };
    let mut cache = CONFIGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((known, result)) = cache.get(&key)
        && *known == digest
    {
        return result.clone();
    }
    let loaded = if digest.is_some() {
        Config::from_file(&key)
    } else {
        Config::from_yaml("", Path::new(".rubocop.yml"))
    }
    .map(|config| LoadedConfig {
        warnings: config.warnings().to_vec(),
        config: config.record_edits(true),
    });
    cache.insert(key, (digest, loaded.clone()));
    loaded
}

/// RuboCop's default `--fail-level`.
const DEFAULT_FAIL_LEVEL: RbcopSeverity = RbcopSeverity::Refactor;

/// The `fail_level` option key.
const FAIL_LEVEL_KEY: &str = "fail_level";

/// The configured fail level, or a message naming the unusable value.
fn fail_level(cfg: &EngineConfig) -> Result<RbcopSeverity, String> {
    match cfg.options.opt_str(FAIL_LEVEL_KEY) {
        None => Ok(DEFAULT_FAIL_LEVEL),
        Some(name) => RbcopSeverity::parse(name).ok_or_else(|| {
            format!("unknown {FAIL_LEVEL_KEY} `{name}`; use info, refactor, convention, warning, error or fatal")
        }),
    }
}

/// An offense is an error when it reaches the fail level, as RuboCop's exit status is; otherwise
/// a warning, or info for RuboCop's `info`.
fn severity(severity: RbcopSeverity, fail_level: RbcopSeverity) -> Severity {
    if severity >= fail_level {
        Severity::Error
    } else if severity == RbcopSeverity::Info {
        Severity::Info
    } else {
        Severity::Warning
    }
}

fn applicability(mode: Mode) -> Applicability {
    match mode {
        Mode::Safe => Applicability::Safe,
        Mode::All => Applicability::Unsafe,
    }
}

/// The offense's correction as a fix, when it has one and `config` would apply it.
fn fix(offense: &Offense, config: &Config) -> Option<Fix> {
    let edits = offense.edits.as_ref().filter(|edits| !edits.is_empty())?;
    let mode = config.autocorrect_mode(offense.cop)?;
    let edits = edits
        .iter()
        .map(|(start, end, replacement)| Edit::new(*start, *end, replacement.as_str()))
        .collect();
    Some(Fix::new(applicability(mode), edits))
}

fn span(index: &LineIndex<'_>, start: usize, end: usize) -> Span {
    let (start_line, start_col) = index.line_col(start);
    let (end_line, end_col) = index.line_col(end.max(start));
    Span {
        start_line,
        start_col,
        end_line,
        end_col,
    }
}

/// Ruby linter backed by `rbcop`. See the module docs.
pub struct RbcopEngine;

impl Engine for RbcopEngine {
    fn overridden_hooks(&self) -> u32 {
        0
    }

    fn name(&self) -> &'static str {
        "rbcop"
    }

    fn languages(&self) -> &'static [Language] {
        LANGUAGES
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            lint: true,
            format: false,
            fix: true,
            project: false,
        }
    }

    /// `fail_level` is read from the lint table; see the module docs.
    fn option_keys(&self, table: OptionTable) -> OptionKeys {
        match table {
            OptionTable::Lint => OptionKeys::declared(&[(FAIL_LEVEL_KEY, OptionType::STRING)]),
            OptionTable::Format | OptionTable::CrossCuttingLint => OptionKeys::declared(&[]),
        }
    }

    fn version(&self) -> &str {
        VERSION
    }

    fn host_hook(&self) -> HostHook {
        HostHook::RubocopConfig
    }

    fn rule_catalog(&self) -> Option<&dyn RuleCatalog> {
        Some(self)
    }

    fn lint(&self, src: &SourceFile, cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
        let fail_level = match fail_level(cfg) {
            Ok(level) => level,
            Err(message) => {
                return Ok(vec![
                    Diagnostic::new("rbcop", Severity::Error, message).with_code("config".to_owned()),
                ]);
            }
        };
        let loaded = match config_for(&src.path) {
            Ok(loaded) => loaded,
            Err(message) => {
                return Ok(vec![
                    Diagnostic::new("rbcop", Severity::Error, message).with_code("config".to_owned()),
                ]);
            }
        };
        if loaded.config.excludes(&src.path) {
            return Ok(Vec::new());
        }
        let report = rbcop::lint(src.content.as_bytes(), &src.path, &loaded.config);
        let index = LineIndex::new(&report.text);
        let fixable = report.text.as_bytes() == src.content.as_bytes();
        let mut diagnostics = Vec::with_capacity(
            loaded.warnings.len() + report.warnings.len() + report.offenses.len() + report.errors.len(),
        );
        let warnings = loaded
            .warnings
            .iter()
            .map(|warning| (warning, "config-warning"))
            .chain(report.warnings.iter().map(|warning| (warning, "file-warning")));
        for (warning, code) in warnings {
            diagnostics.push(Diagnostic::new("rbcop", Severity::Warning, warning.clone()).with_code(code.to_owned()));
        }
        for offense in report.offenses {
            if offense.disabled {
                continue;
            }
            let location = if offense.global {
                None
            } else {
                Some(span(&index, offense.start, offense.end))
            };
            let fixes: Vec<Fix> = fixable
                .then(|| fix(&offense, &loaded.config))
                .flatten()
                .into_iter()
                .collect();
            diagnostics.push(
                Diagnostic::new("rbcop", severity(offense.severity, fail_level), offense.message)
                    .with_code(offense.cop.to_owned())
                    .with_span(location)
                    .with_fixes(fixes),
            );
        }
        for error in report.errors {
            diagnostics.push(Diagnostic::new("rbcop", Severity::Error, error).with_code("internal".to_owned()));
        }
        Ok(diagnostics)
    }
}

impl RuleCatalog for RbcopEngine {
    fn rules(&self) -> Vec<RuleDescriptor> {
        rbcop::cops()
            .into_iter()
            .map(|cop| RuleDescriptor {
                code: cop.name.to_owned(),
                language: None,
                default_severity: severity(RbcopSeverity::Convention, DEFAULT_FAIL_LEVEL),
                description: None,
                url: None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poly_engine_api::config::GlobalDefaults;

    fn make_src(path: PathBuf, content: &str) -> SourceFile {
        SourceFile {
            path,
            language: Language::Ruby,
            content: content.into(),
        }
    }

    fn default_cfg() -> EngineConfig {
        EngineConfig {
            globals: GlobalDefaults::default(),
            indent_width: 2,
            options: toml::Table::new(),
        }
    }

    #[test]
    fn engine_metadata() {
        let engine = RbcopEngine;
        assert_eq!(engine.name(), "rbcop");
        assert_eq!(engine.languages(), &[Language::Ruby]);
        let caps = engine.capabilities();
        assert!(caps.lint);
        assert!(!caps.format);
        assert!(caps.fix);
        assert_eq!(engine.host_hook(), HostHook::RubocopConfig);
    }

    #[test]
    fn lints_ruby_with_diagnostics() {
        let engine = RbcopEngine;
        let src = make_src(PathBuf::from("test.rb"), "x = [1,2]\n");
        let diags = engine.lint(&src, &default_cfg()).unwrap();
        assert!(
            diags
                .iter()
                .any(|d| d.code.as_deref() == Some("Layout/SpaceAfterComma")),
            "{diags:?}"
        );
        let d = diags
            .iter()
            .find(|d| d.code.as_deref() == Some("Layout/SpaceAfterComma"))
            .unwrap();
        assert_eq!(d.engine, "rbcop");
        assert_eq!(d.severity, Severity::Error);
        let span = d.span.expect("located offense");
        assert_eq!(span.start_line, 1);
    }
}
