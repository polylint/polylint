//! Ruby linter backend wrapping the in-process `rbcop` crate (RuboCop-compatible, Prism-based).
//!
//! Lint-only for now: the crate's public 0.4 API does not expose per-offense corrections with
//! safe/unsafe applicability (upstream costajohnt/rbcop#857), so `--fix` is not wired yet.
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
use poly_engine_api::engine::{Capabilities, Diagnostic, Engine, OptionKeys, OptionTable, Severity, SourceFile, Span};
use poly_engine_api::host_hooks::{HostHook, rubocop_config};
use poly_engine_api::language::Language;
use poly_engine_api::line_index::LineIndex;
use rbcop::{Config, Severity as RbcopSeverity};

/// Cache-key version: the rbcop crate version plus a marker for this backend's mapping.
const VERSION: &str = "rbcop-0.4.0+lint2";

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
        config,
    });
    cache.insert(key, (digest, loaded.clone()));
    loaded
}

fn severity(severity: RbcopSeverity) -> Severity {
    match severity {
        RbcopSeverity::Fatal | RbcopSeverity::Error | RbcopSeverity::Warning => Severity::Error,
        RbcopSeverity::Info => Severity::Info,
        RbcopSeverity::Refactor | RbcopSeverity::Convention => Severity::Warning,
    }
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
            fix: false,
            project: false,
        }
    }

    fn option_keys(&self, _table: OptionTable) -> OptionKeys {
        OptionKeys::declared(&[])
    }

    fn version(&self) -> &str {
        VERSION
    }

    fn host_hook(&self) -> HostHook {
        HostHook::RubocopConfig
    }

    fn lint(&self, src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<Vec<Diagnostic>> {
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
        let mut diagnostics = Vec::with_capacity(loaded.warnings.len() + report.offenses.len() + report.errors.len());
        for warning in &loaded.warnings {
            diagnostics.push(
                Diagnostic::new("rbcop", Severity::Warning, warning.clone()).with_code("config-warning".to_owned()),
            );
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
            diagnostics.push(
                Diagnostic::new("rbcop", severity(offense.severity), offense.message)
                    .with_code(offense.cop.to_owned())
                    .with_span(location),
            );
        }
        for error in report.errors {
            diagnostics.push(Diagnostic::new("rbcop", Severity::Error, error).with_code("internal".to_owned()));
        }
        Ok(diagnostics)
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
        assert!(!caps.fix);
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
        assert_eq!(d.severity, Severity::Warning);
        let span = d.span.expect("located offense");
        assert_eq!(span.start_line, 1);
    }
}
