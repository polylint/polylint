//! What a run's executor answers to a version probe never reaches a later local run's cache key
//! (ADR 0099). The version memos are process-wide, so this stays its own test binary: the executor
//! run must be the first to fill them.

use std::sync::Arc;

use poly_config::RunContext;
use poly_config::trust::TrustMode;
use poly_core::engine::Engine;
use poly_core::engines::native_tool::NativeToolEngine;
use poly_core::language::Language;
use poly_engine_api::tool_executor::{RunContextToolsExt, ToolExecutor, ToolInvocation, ToolOutput};

#[derive(Debug)]
struct Fake;

impl ToolExecutor for Fake {
    fn run(&self, _call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::exited(0, b"fake 9.9.9\n".to_vec(), Vec::new()))
    }
}

#[test]
fn an_executor_probe_does_not_reach_a_local_runs_version() {
    let context = Arc::new(
        RunContext::builder(TrustMode::Unenforced)
            .tool_executor(Arc::new(Fake))
            .build(),
    );
    let root = tempfile::tempdir().expect("tempdir");
    let unrooted = NativeToolEngine::for_language(Language::Go);
    let rooted = NativeToolEngine::for_language(Language::Rust);
    let rooted_version = || {
        let _root = poly_engine_api::run_root::enter(Some(Arc::from(root.path())));
        rooted.version().to_owned()
    };

    {
        let _entered = context.enter();
        assert!(!unrooted.version().contains("fake 9.9.9"));
        assert!(!rooted_version().contains("fake 9.9.9"));
        assert!(unrooted.run_context(&config()).contains("executor:fake 9.9.9"));
    }

    let local = unrooted.version();
    assert!(
        !local.contains("fake 9.9.9") && !local.contains("run-scoped"),
        "{local}"
    );
    let local = rooted_version();
    assert!(
        !local.contains("fake 9.9.9") && !local.contains("run-scoped"),
        "{local}"
    );
}

fn config() -> poly_core::config::EngineConfig {
    poly_core::config::EngineConfig {
        globals: poly_core::config::GlobalDefaults::default(),
        indent_width: 4,
        options: toml::Table::new(),
    }
}
