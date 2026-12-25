//! The seam through which a run starts the subprocess engines and tools it relies on (ADR 0099).
//!
//! Native formatters, catalog tools, recipe tools and the version and presence probes all reach
//! one function in `poly-core`, which describes the call as a [`ToolInvocation`] and hands it to
//! the run's [`ToolExecutor`]. The default executor starts a local process under the call's
//! [`ToolBudget`]; a host replaces it to run tools in a container or as another user, to route
//! them to a remote executor, to record and replay them in tests, or to apply its own policy.
//!
//! The executor travels in the run's [`RunContext`] as a [`ToolRunConfig`], like every other
//! per-run seam (ADR 0083), and is read back on the worker that makes the call with
//! [`ToolRunConfig::current`]. Without a context, or with one that sets none of it, every tool
//! runs locally as it always has.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use poly_config::{RunContext, RunContextBuilder};

/// Captured stdout is a formatted file or a report; beyond this the run is refused.
pub const DEFAULT_STDOUT_CAP: usize = 256 * 1024 * 1024;
/// stderr is only ever quoted in an error message, so it is capped at a fixed size.
pub const STDERR_CAP: usize = 64 * 1024;

/// What kind of invocation is being run, which sets its default [`ToolBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    /// One file through a stdin formatter or linter.
    PerFile,
    /// A `--version` or presence probe.
    Probe,
    /// A recipe unit or a batch of files: a whole module, chart or thousands of members.
    Unit,
}

impl ToolKind {
    /// The budget a call of this kind has when nothing overrides it.
    #[must_use]
    pub fn default_budget(self) -> ToolBudget {
        let timeout = match self {
            Self::PerFile => Duration::from_secs(60),
            Self::Probe => Duration::from_secs(10),
            Self::Unit => Duration::from_secs(30 * 60),
        };
        ToolBudget::new(Some(timeout), DEFAULT_STDOUT_CAP)
    }
}

/// How long a call may run and how much stdout it may produce.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolBudget {
    /// The deadline after which the tool is killed; `None` is unlimited.
    pub timeout: Option<Duration>,
    /// Bytes of stdout kept; a tool that writes more is refused rather than truncated.
    pub stdout_cap: usize,
}

impl ToolBudget {
    /// A budget with `timeout` (`None`: unlimited) and `stdout_cap` bytes of stdout.
    #[must_use]
    pub const fn new(timeout: Option<Duration>, stdout_cap: usize) -> Self {
        Self { timeout, stdout_cap }
    }

    /// The same budget with another deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// The same budget with another stdout cap.
    #[must_use]
    pub fn with_stdout_cap(mut self, stdout_cap: usize) -> Self {
        self.stdout_cap = stdout_cap;
        self
    }
}

/// Per-run replacements for the default budget of each [`ToolKind`].
///
/// A kind that is set uses exactly that budget, ahead of `POLY_TOOL_TIMEOUT_SECS` and the
/// default; a kind that is not set keeps the environment value or the default.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolBudgets {
    /// Replaces the budget of [`ToolKind::PerFile`] calls.
    pub per_file: Option<ToolBudget>,
    /// Replaces the budget of [`ToolKind::Probe`] calls.
    pub probe: Option<ToolBudget>,
    /// Replaces the budget of [`ToolKind::Unit`] calls.
    pub unit: Option<ToolBudget>,
}

impl ToolBudgets {
    /// The same `budget` for every kind.
    #[must_use]
    pub fn all(budget: ToolBudget) -> Self {
        Self {
            per_file: Some(budget),
            probe: Some(budget),
            unit: Some(budget),
        }
    }

    /// The replacement for `kind`, if one is set.
    #[must_use]
    pub fn get(&self, kind: ToolKind) -> Option<ToolBudget> {
        match kind {
            ToolKind::PerFile => self.per_file,
            ToolKind::Probe => self.probe,
            ToolKind::Unit => self.unit,
        }
    }
}

/// The tool outlived its deadline and was killed.
#[derive(Debug)]
pub struct TimedOut {
    tool: String,
    after: Duration,
}

impl TimedOut {
    /// The error for `tool` killed after running for `after`; an executor that enforces the
    /// budget itself returns this so a timeout reads the same whoever ran the tool.
    #[must_use]
    pub fn new(tool: impl Into<String>, after: Duration) -> Self {
        Self {
            tool: tool.into(),
            after,
        }
    }
}

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "'{}' timed out after {}s and was killed (raise the run's tool budget if it sets one, otherwise \
             POLY_TOOL_TIMEOUT_SECS; 0 for none)",
            self.tool,
            self.after.as_secs()
        )
    }
}

impl std::error::Error for TimedOut {}

/// One call to a tool, as the executor receives it.
///
/// Built from the `Command` the call site prepared, so the program, arguments, working directory
/// and environment changes are exactly what a local run would use. A relative working directory
/// has already been anchored at the run root. [`Command::env_clear`] is not representable and is
/// never used by the call sites.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    /// What the tool is called in messages: the binary name or the launcher's program.
    pub tool: String,
    /// The program to start, as the call site named it (a name for `PATH` or a path).
    pub program: OsString,
    /// Arguments after the program.
    pub args: Vec<OsString>,
    /// The working directory; `None` is the executor's own.
    pub cwd: Option<PathBuf>,
    /// Environment changes on top of the executor's environment: a value sets, `None` removes.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// Bytes fed to the tool's stdin; `None` closes it.
    pub stdin: Option<Arc<[u8]>>,
    /// What kind of call this is.
    pub kind: ToolKind,
    /// The deadline and stdout cap this call runs under, already resolved against the run's
    /// overrides, `POLY_TOOL_TIMEOUT_SECS` and the kind's default.
    pub budget: ToolBudget,
}

impl ToolInvocation {
    /// Describe `command` as the call `tool` makes, under `budget`.
    #[must_use]
    pub fn from_command(
        command: &Command,
        tool: &str,
        stdin: Option<Arc<[u8]>>,
        kind: ToolKind,
        budget: ToolBudget,
    ) -> Self {
        Self {
            tool: tool.to_owned(),
            program: command.get_program().to_owned(),
            args: command.get_args().map(ToOwned::to_owned).collect(),
            cwd: command.get_current_dir().map(ToOwned::to_owned),
            env: command
                .get_envs()
                .map(|(name, value)| (name.to_owned(), value.map(ToOwned::to_owned)))
                .collect(),
            stdin,
            kind,
            budget,
        }
    }

    /// A [`Command`] that starts this call locally, without stdio set up: for an executor that
    /// runs the tool on this host, possibly after changing the program or arguments.
    #[must_use]
    pub fn to_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        for (name, value) in &self.env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }
}

/// What a finished call produced.
#[non_exhaustive]
#[derive(Debug)]
pub struct ToolOutput {
    /// How the tool ended.
    pub status: ExitStatus,
    /// Captured stdout, at most the call's [`ToolBudget::stdout_cap`].
    pub stdout: Vec<u8>,
    /// Captured stderr, at most [`STDERR_CAP`] bytes.
    pub stderr: Vec<u8>,
    /// A failure feeding stdin; only meaningful when the tool otherwise succeeded.
    pub stdin_error: Option<std::io::Error>,
    /// A pipe was still held open by a leftover process after the grace period, so the captured
    /// output may be cut short.
    pub drain_incomplete: bool,
    /// The tool's own user plus system CPU time, where the executor can report it.
    pub cpu: Option<Duration>,
}

impl ToolOutput {
    /// An output with `status`, `stdout` and `stderr`, with no stdin error, a complete drain and
    /// no CPU time.
    #[must_use]
    pub fn new(status: ExitStatus, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            status,
            stdout,
            stderr,
            stdin_error: None,
            drain_incomplete: false,
            cpu: None,
        }
    }

    /// An output for a tool that exited with `code`: for an executor that did not start a local
    /// process (a remote one, or a test double) and so has no [`ExitStatus`] of its own.
    #[must_use]
    pub fn exited(code: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self::new(exit_status(code), stdout, stderr)
    }

    /// The first non-empty stderr line, for naming why a tool refused.
    #[must_use]
    pub fn stderr_first_line(&self) -> String {
        String::from_utf8_lossy(&self.stderr)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_owned()
    }

    /// An error naming the tool, how it ended and what it said, for a run that must not be
    /// mistaken for a clean pass.
    #[must_use]
    pub fn failure(&self, tool: &str) -> anyhow::Error {
        let how = match self.status.code() {
            Some(code) => format!("exited with status {code}"),
            None => "was killed by a signal".to_owned(),
        };
        match self.stderr_first_line() {
            line if line.is_empty() => anyhow::anyhow!("'{tool}' {how}"),
            line => anyhow::anyhow!("'{tool}' {how}: {line}"),
        }
    }
}

#[cfg(unix)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    // A Unix status carries only the low eight bits, so `256` would become the success status. A
    // nonzero code that does not fit keeps its failure as a generic nonzero status, so a remote
    // executor can never report a failed tool as successful. Windows keeps the full `u32` code.
    let code = if code != 0 && !(0..=255).contains(&code) {
        1
    } else {
        code
    };
    ExitStatus::from_raw((code & 0xff) << 8)
}

#[cfg(windows)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(code as u32)
}

/// Starts the tools a run calls.
///
/// The call site runs on a rayon worker and blocks until the tool is done, so the trait is
/// synchronous; an adapter over an async service blocks on it. An implementation:
///
/// - returns `Err` when the program cannot be started at all (absent, not executable, refused by
///   policy): a probe reads that as "the tool is not available";
/// - returns `Ok` for a tool that ran and failed, with its status and stderr;
/// - enforces `call.budget` (a deadline overrun is [`TimedOut`]) and does not return more stdout
///   than `call.budget.stdout_cap`;
/// - may be called from many workers at once.
pub trait ToolExecutor: std::fmt::Debug + Send + Sync {
    /// Run `call` to completion and return what it produced.
    ///
    /// # Errors
    ///
    /// When the tool cannot be started, outlives its budget, or writes more than its stdout cap.
    fn run(&self, call: &ToolInvocation) -> anyhow::Result<ToolOutput>;
}

/// What a probe learned, memoised for one run.
///
/// The process-wide probe memos are shared by every run in the process, so a run whose tools go
/// through its own executor (which may see other binaries, or none) cannot read or fill them.
///
/// The answers, "not available" included, live as long as the [`RunContext`] that carries this memo,
/// so every run reusing that context shares them.
#[derive(Debug, Default)]
pub struct ProbeMemo(Mutex<HashMap<String, Option<String>>>);

impl ProbeMemo {
    /// The answer memoised for `key`, else the result of `probe`, which is then remembered.
    pub fn get_or_probe(&self, key: &str, probe: impl FnOnce() -> Option<String>) -> Option<String> {
        if let Some(known) = self.lock().get(key) {
            return known.clone();
        }
        let found = probe();
        self.lock().insert(key.to_owned(), found.clone());
        found
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Option<String>>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The tool-running settings of one run, carried by its [`RunContext`].
///
/// Set them with [`RunContextToolsExt`] on the context builder and read them on a worker with
/// [`ToolRunConfig::current`].
#[derive(Debug, Clone, Default)]
pub struct ToolRunConfig {
    executor: Option<Arc<dyn ToolExecutor>>,
    budgets: ToolBudgets,
    probes: Arc<ProbeMemo>,
}

impl ToolRunConfig {
    /// The settings of the run pinned on the calling thread; `None` when there is no context or
    /// it sets none, so the caller runs tools locally with the process-wide defaults.
    #[must_use]
    pub fn current() -> Option<Self> {
        RunContext::current()?.extension::<Self>().cloned()
    }

    /// The run's executor; `None` runs the tool locally.
    #[must_use]
    pub fn executor(&self) -> Option<&Arc<dyn ToolExecutor>> {
        self.executor.as_ref()
    }

    /// The run's replacements for the default budgets.
    #[must_use]
    pub fn budgets(&self) -> &ToolBudgets {
        &self.budgets
    }

    /// The probe answers of this run.
    #[must_use]
    pub fn probes(&self) -> &ProbeMemo {
        &self.probes
    }
}

/// Builder methods that set a run's tool-running settings on a [`RunContextBuilder`].
pub trait RunContextToolsExt: Sized {
    /// Start every tool of the run through `executor`, probes included.
    ///
    /// Probe answers, "not available" included, are kept for the life of the built context: build a
    /// new one when the tools the executor can see change.
    #[must_use]
    fn tool_executor(self, executor: Arc<dyn ToolExecutor>) -> Self;

    /// Replace the default budgets of the run's tool calls; see [`ToolBudgets`].
    #[must_use]
    fn tool_budgets(self, budgets: ToolBudgets) -> Self;
}

impl RunContextToolsExt for RunContextBuilder {
    fn tool_executor(self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.extension_with::<ToolRunConfig>(|config| config.executor = Some(executor))
    }

    fn tool_budgets(self, budgets: ToolBudgets) -> Self {
        self.extension_with::<ToolRunConfig>(|config| config.budgets = budgets)
    }
}

#[cfg(test)]
mod tests;
