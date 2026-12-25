//! Who formats a Ruby file: `rubyfmt`, or `rbcop` applying its safe autocorrections.
//!
//! Formatters chain, and the two disagree about quotes, hash braces and indentation, so each would
//! rewrite what the other wrote. The `formatter` option of the `rbcop` engine
//! ([`Formatter`]) names one; a plan holding both leaves each file to it. `rbcop` declines the
//! files `rubyfmt` keeps (in its own `format`), and the wrapper here makes `rubyfmt` decline the
//! files `rbcop` takes, so the choice holds whichever version of the `ruby` component is installed.

use poly_engine_api::host_hooks::rubocop_config::Formatter;

use super::format_scope::{Claim, FormatScope};
use crate::config::{Config, Kind};
use crate::engine::Engine;
use crate::language::Language;

const RUBYFMT: &str = "rubyfmt";
const RBCOP: &str = "rbcop";

/// `engines` with `rubyfmt` declining the files `rbcop` formats, when the plan holds both.
///
/// A plan without a formatting `rbcop` (switched off, deselected, its component absent or standing in
/// as unavailable) leaves `rubyfmt` formatting every file: a file is never left with no formatter because the other one is missing.
pub(crate) fn scope(
    engines: Vec<Box<dyn Engine>>,
    language: &Language,
    config: &Config,
    kind: Kind,
) -> Vec<Box<dyn Engine>> {
    if kind != Kind::Format || *language != Language::Ruby || !engines.iter().any(|engine| engine.name() == RUBYFMT) {
        return engines;
    }
    let Some(rbcop) = engines.iter().find(|engine| engine.name() == RBCOP) else {
        return engines;
    };
    let rbcop_config = config.engine_config(language, RBCOP, kind);
    if !rbcop.provides_language_format(language, &rbcop_config) {
        return engines;
    }
    let options = rbcop_config.options;
    // A name that is no formatter is reported by `rbcop` itself; `rubyfmt` keeps every file meanwhile.
    let Ok(formatter) = Formatter::from_options(&options) else {
        return engines;
    };
    engines
        .into_iter()
        .map(|engine| -> Box<dyn Engine> {
            if engine.name() == RUBYFMT {
                Box::new(FormatScope::with_claims(
                    engine,
                    vec![Claim::when(move |path| formatter.rbcop_formats(path))],
                ))
            } else {
                engine
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::EngineConfig;
    use crate::engine::{Capabilities, FormatOutput, PlanPolicy, SourceFile};

    /// A formatter that rewrites every file to its own name.
    struct Named(&'static str);

    impl Engine for Named {
        fn name(&self) -> &'static str {
            self.0
        }

        fn languages(&self) -> &'static [Language] {
            &[Language::Ruby]
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities {
                lint: false,
                format: true,
                fix: false,
                project: false,
            }
        }

        fn version(&self) -> &str {
            "0"
        }

        fn format(&self, _src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<FormatOutput> {
            Ok(FormatOutput::Formatted(self.0.to_owned()))
        }
    }

    /// An `rbcop` that formats nothing, like the stand-in for an unavailable component.
    struct Unavailable;

    impl Engine for Unavailable {
        fn name(&self) -> &'static str {
            RBCOP
        }

        fn languages(&self) -> &'static [Language] {
            &[Language::Ruby]
        }

        fn capabilities(&self) -> Capabilities {
            Named(RBCOP).capabilities()
        }

        fn version(&self) -> &str {
            "0"
        }

        fn plan_policy(&self) -> Option<&dyn PlanPolicy> {
            Some(self)
        }
    }

    impl PlanPolicy for Unavailable {
        fn provides_language_format(&self, _language: &Language, _cfg: &EngineConfig) -> bool {
            false
        }
    }

    fn config(fmt: &str) -> Config {
        Config {
            fmt: toml::from_str(fmt).expect("valid fmt tables"),
            ..Config::default()
        }
    }

    fn plan(names: &[&'static str]) -> Vec<Box<dyn Engine>> {
        names
            .iter()
            .map(|name| Box::new(Named(name)) as Box<dyn Engine>)
            .collect()
    }

    fn format(engines: &[Box<dyn Engine>], name: &str, path: &Path) -> Option<String> {
        let engine = engines.iter().find(|engine| engine.name() == name)?;
        let src = SourceFile {
            path: path.to_path_buf(),
            language: Language::Ruby,
            content: "x".into(),
        };
        let cfg = Config::default().engine_config(&Language::Ruby, name, Kind::Format);
        match engine.format(&src, &cfg).expect("format") {
            FormatOutput::Formatted(text) => Some(text),
            FormatOutput::Unchanged => None,
        }
    }

    fn repo(with_config: bool) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(".git")).expect("git dir");
        if with_config {
            std::fs::write(dir.path().join(".rubocop.yml"), "AllCops:\n  NewCops: enable\n").expect("config");
        }
        let file = dir.path().join("a.rb");
        poly_engine_api::host_hooks::rubocop_config::forget();
        (dir, file)
    }

    #[test]
    fn auto_gives_a_governed_file_to_rbcop_and_any_other_to_rubyfmt() {
        let (_governed, with) = repo(true);
        let (_free, without) = repo(false);
        let engines = scope(plan(&["rubyfmt", "rbcop"]), &Language::Ruby, &config(""), Kind::Format);
        assert_eq!(format(&engines, "rubyfmt", &with), None);
        assert_eq!(format(&engines, "rubyfmt", &without).as_deref(), Some("rubyfmt"));
    }

    #[test]
    fn an_explicit_formatter_overrides_the_rubocop_config() {
        let (_dir, file) = repo(true);
        let rubyfmt = config("[ruby.rbcop]\nformatter = \"rubyfmt\"\n");
        let engines = scope(plan(&["rubyfmt", "rbcop"]), &Language::Ruby, &rubyfmt, Kind::Format);
        assert_eq!(format(&engines, "rubyfmt", &file).as_deref(), Some("rubyfmt"));

        let (_dir, file) = repo(false);
        let rbcop = config("[ruby.rbcop]\nformatter = \"rbcop\"\n");
        let engines = scope(plan(&["rubyfmt", "rbcop"]), &Language::Ruby, &rbcop, Kind::Format);
        assert_eq!(format(&engines, "rubyfmt", &file), None);
    }

    #[test]
    fn rubyfmt_keeps_every_file_when_rbcop_is_not_in_the_plan() {
        let (_dir, file) = repo(true);
        let engines = scope(plan(&["rubyfmt"]), &Language::Ruby, &config(""), Kind::Format);
        assert_eq!(format(&engines, "rubyfmt", &file).as_deref(), Some("rubyfmt"));
    }

    #[test]
    fn rubyfmt_keeps_every_file_when_the_planned_rbcop_cannot_format() {
        let (_dir, file) = repo(true);
        let mut engines = plan(&["rubyfmt"]);
        engines.push(Box::new(Unavailable));
        let engines = scope(engines, &Language::Ruby, &config(""), Kind::Format);
        assert_eq!(format(&engines, "rubyfmt", &file).as_deref(), Some("rubyfmt"));
    }

    #[test]
    fn only_a_ruby_format_plan_is_scoped() {
        let (_dir, file) = repo(true);
        let lint = scope(plan(&["rubyfmt", "rbcop"]), &Language::Ruby, &config(""), Kind::Lint);
        assert_eq!(format(&lint, "rubyfmt", &file).as_deref(), Some("rubyfmt"));
        let other = scope(
            plan(&["rubyfmt", "rbcop"]),
            &Language::Python,
            &config(""),
            Kind::Format,
        );
        assert_eq!(format(&other, "rubyfmt", &file).as_deref(), Some("rubyfmt"));
    }

    #[test]
    fn a_cached_rubyfmt_result_is_keyed_on_who_formats_the_file() {
        let (_governed, with) = repo(true);
        let (_free, without) = repo(false);
        let engines = scope(plan(&["rubyfmt", "rbcop"]), &Language::Ruby, &config(""), Kind::Format);
        let cfg = Config::default().engine_config(&Language::Ruby, "rubyfmt", Kind::Format);
        let rubyfmt = engines
            .iter()
            .find(|engine| engine.name() == "rubyfmt")
            .expect("planned");
        assert_eq!(rubyfmt.format_input_salt(&with, &cfg).as_deref(), Some("claimed=true"));
        assert_eq!(
            rubyfmt.format_input_salt(&without, &cfg).as_deref(),
            Some("claimed=false")
        );
    }
}
