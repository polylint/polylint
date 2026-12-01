//! An engine that declines a buffer another formatter already changed must not let that buffer
//! reach disk: the file reports an error and stays as it was. The provider slot is process-global,
//! so this lives in its own binary.

use std::path::PathBuf;

use poly_core::{
    Capabilities, Config, Engine, FormatOutput, Language, RunOptions, SourceFile, register_engine_provider,
};
use poly_engine_api::config::EngineConfig;
use poly_engine_api::declined::Declined;

struct Probe {
    name: &'static str,
    declines: bool,
}

impl Engine for Probe {
    fn name(&self) -> &'static str {
        self.name
    }

    fn languages(&self) -> &'static [Language] {
        &[Language::Elixir]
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

    fn format(&self, src: &SourceFile, _cfg: &EngineConfig) -> anyhow::Result<FormatOutput> {
        if self.declines {
            return Err(anyhow::Error::new(Declined("source does not parse".to_owned())));
        }
        Ok(FormatOutput::Formatted(src.content.replace("old", "new")))
    }
}

fn provider(lang: &Language) -> Vec<Box<dyn Engine>> {
    match lang {
        Language::Elixir => vec![
            Box::new(Probe {
                name: "rewriter",
                declines: false,
            }),
            Box::new(Probe {
                name: "decliner",
                declines: true,
            }),
        ],
        _ => Vec::new(),
    }
}

#[test]
fn a_decline_after_another_formatter_changed_the_file_fails_it_and_writes_nothing() {
    register_engine_provider(provider).expect("first registration succeeds");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.ex");
    std::fs::write(&file, "old\n").unwrap();
    let options = RunOptions {
        no_cache: true,
        jobs: Some(1),
        explicit_config: true,
        ..RunOptions::default()
    };

    let run = poly_core::format_run(&[PathBuf::from(dir.path())], &Config::default(), &options, true, false).unwrap();

    assert_eq!(
        run.errors.len(),
        1,
        "errors: {:?}; results: {:?}",
        run.errors,
        run.results
    );
    assert!(
        run.errors[0]
            .message
            .contains("declined the file after another changed it")
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "old\n");
}
