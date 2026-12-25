use std::ffi::OsString;

use poly_config::trust::TrustMode;

use super::*;

#[derive(Debug)]
struct Canned;

impl ToolExecutor for Canned {
    fn run(&self, _call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::exited(0, b"ok".to_vec(), Vec::new()))
    }
}

#[test]
fn kinds_default_to_their_own_deadline_and_the_shared_stdout_cap() {
    let timeouts = [
        (ToolKind::PerFile, 60),
        (ToolKind::Probe, 10),
        (ToolKind::Unit, 30 * 60),
    ];
    for (kind, secs) in timeouts {
        assert_eq!(
            kind.default_budget(),
            ToolBudget::new(Some(Duration::from_secs(secs)), DEFAULT_STDOUT_CAP),
            "{kind:?}"
        );
    }
}

#[test]
fn a_command_round_trips_through_an_invocation() {
    let mut command = Command::new("tool");
    command
        .args(["--flag", "value"])
        .current_dir("/work")
        .env("KEEP", "1")
        .env_remove("DROP");
    let call = ToolInvocation::from_command(
        &command,
        "tool",
        Some(Arc::from(&b"in"[..])),
        ToolKind::PerFile,
        ToolKind::PerFile.default_budget(),
    );
    assert_eq!(call.program, OsString::from("tool"));
    assert_eq!(call.args, [OsString::from("--flag"), OsString::from("value")]);
    assert_eq!(call.cwd.as_deref(), Some(std::path::Path::new("/work")));
    assert_eq!(
        call.env,
        [
            (OsString::from("DROP"), None),
            (OsString::from("KEEP"), Some(OsString::from("1")))
        ]
    );
    assert_eq!(call.stdin.as_deref(), Some(&b"in"[..]));

    let rebuilt = call.to_command();
    assert_eq!(rebuilt.get_program(), command.get_program());
    assert_eq!(
        rebuilt.get_args().collect::<Vec<_>>(),
        command.get_args().collect::<Vec<_>>()
    );
    assert_eq!(rebuilt.get_current_dir(), command.get_current_dir());
    assert_eq!(
        rebuilt.get_envs().collect::<Vec<_>>(),
        command.get_envs().collect::<Vec<_>>()
    );
}

#[test]
fn an_exited_output_reports_its_code_and_names_the_failure() {
    let output = ToolOutput::exited(3, Vec::new(), b"\n  bad key\nmore\n".to_vec());
    assert_eq!(output.status.code(), Some(3));
    assert!(!output.status.success());
    assert_eq!(output.stderr_first_line(), "bad key");
    assert_eq!(output.failure("t").to_string(), "'t' exited with status 3: bad key");
    assert!(ToolOutput::exited(0, Vec::new(), Vec::new()).status.success());
    assert_eq!(
        ToolOutput::exited(0, Vec::new(), Vec::new()).failure("t").to_string(),
        "'t' exited with status 0"
    );
}

#[cfg(unix)]
#[test]
fn a_nonzero_code_that_does_not_fit_a_unix_status_is_still_a_failure() {
    let output = ToolOutput::exited(256, Vec::new(), Vec::new());

    assert!(!output.status.success(), "256 must not collapse to the success status");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.failure("t").to_string().ends_with("status 1"));
}

#[cfg(windows)]
#[test]
fn a_windows_code_beyond_one_byte_is_preserved() {
    let output = ToolOutput::exited(256, Vec::new(), Vec::new());

    assert!(!output.status.success());
    assert_eq!(
        output.status.code(),
        Some(256),
        "a Windows status carries the full u32, so 256 must not be normalized"
    );
    assert!(output.failure("t").to_string().ends_with("status 256"));
}

#[test]
fn budgets_pick_the_override_of_their_kind() {
    let slow = ToolBudget::new(None, 10);
    let budgets = ToolBudgets {
        unit: Some(slow),
        ..ToolBudgets::default()
    };
    assert_eq!(budgets.get(ToolKind::Unit), Some(slow));
    assert_eq!(budgets.get(ToolKind::Probe), None);
    assert_eq!(ToolBudgets::all(slow).get(ToolKind::PerFile), Some(slow));
}

#[test]
fn a_context_carries_the_executor_and_budgets_composed_across_builder_calls() {
    let budget = ToolBudget::new(Some(Duration::from_secs(1)), 5);
    let context = Arc::new(
        RunContext::builder(TrustMode::Enforce)
            .tool_executor(Arc::new(Canned))
            .tool_budgets(ToolBudgets::all(budget))
            .build(),
    );
    assert!(ToolRunConfig::current().is_none());
    let _entered = context.enter();
    let config = ToolRunConfig::current().expect("tool settings");
    assert!(config.executor().is_some());
    assert_eq!(config.budgets().get(ToolKind::Probe), Some(budget));
}

#[test]
fn a_context_without_tool_settings_reads_as_none() {
    let context = Arc::new(RunContext::builder(TrustMode::Enforce).build());
    let _entered = context.enter();
    assert!(ToolRunConfig::current().is_none());
}

#[test]
fn the_probe_memo_remembers_present_and_absent_answers() {
    let memo = ProbeMemo::default();
    let mut calls = 0;
    for _ in 0..2 {
        assert_eq!(
            memo.get_or_probe("present", || {
                calls += 1;
                Some("1.0".to_owned())
            }),
            Some("1.0".to_owned())
        );
        assert_eq!(
            memo.get_or_probe("absent", || {
                calls += 1;
                None
            }),
            None
        );
    }
    assert_eq!(calls, 2);
}

#[test]
fn a_timeout_names_both_ways_to_raise_the_limit() {
    let message = TimedOut::new("x", Duration::from_secs(5)).to_string();
    assert!(message.contains("tool budget"), "{message}");
    assert!(message.contains("POLY_TOOL_TIMEOUT_SECS"), "{message}");
}
