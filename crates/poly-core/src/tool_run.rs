//! Run a subprocess engine under a deadline with bounded output capture.
//!
//! `Command::output` waits forever and buffers without limit, so one hung
//! `gofmt` or `golangci-lint` would pin a rayon worker for good. [`run`] bounds
//! both, and on expiry kills the child's whole process group so a wrapper script
//! cannot leave the real tool running.
//!
//! Every tool the runner starts goes through [`run`], which describes the call as a
//! [`ToolInvocation`] and hands it to the run's [`ToolExecutor`] (ADR 0099); [`LocalProcess`] is the
//! executor of a run that sets none.

use std::cell::Cell;
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use poly_config::{RunControl, Stopped};
use poly_engine_api::tool_executor::{
    STDERR_CAP, TimedOut, ToolBudget, ToolExecutor, ToolInvocation, ToolKind, ToolOutput, ToolRunConfig,
};

use crate::children;

/// The kind of a tool call, which sets its default deadline.
pub(crate) use poly_engine_api::tool_executor::ToolKind as Budget;

/// How long output pipes may stay open after the tool itself has exited. A
/// daemon the tool started (gradle, bazel, dart servers) inherits them and
/// would otherwise hang the worker until it dies.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// CPU time and spawn count of the child processes a thread has waited for.
///
/// Monotonic per thread, so a caller measures a region as the difference of two
/// snapshots. `cpu` is `None` where the platform reports no per-child usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChildUsage {
    pub(crate) cpu: Option<Duration>,
    pub(crate) spawns: u64,
}

thread_local! {
    static CHILD_USAGE: Cell<ChildUsage> = const { Cell::new(ChildUsage { cpu: None, spawns: 0 }) };
}

/// The child usage accumulated so far by tool runs made on the calling thread.
///
/// [`run_for`] blocks its caller until the child is reaped, so a child's CPU
/// lands on exactly the worker that waited for it: two rayon workers running
/// tools at once never see each other's children, unlike a process-wide
/// `RUSAGE_CHILDREN` delta.
pub(crate) fn thread_child_usage() -> ChildUsage {
    CHILD_USAGE.with(Cell::get)
}

fn note_child(cpu: Option<Duration>) {
    CHILD_USAGE.with(|cell| {
        let now = cell.get();
        cell.set(ChildUsage {
            cpu: match (now.cpu, cpu) {
                (Some(total), Some(add)) => Some(total + add),
                (None, Some(add)) => Some(add),
                (total, None) => total,
            },
            spawns: now.spawns + 1,
        });
    });
}

/// Wait for `child` and report its own user + system CPU time.
///
/// `wait4` on the child's pid returns that one child's `rusage` (including the
/// descendants it reaped), where `getrusage(RUSAGE_CHILDREN)` would mix in every
/// child any thread of the process had reaped.
#[cfg(unix)]
fn reap(child: &mut Child) -> std::io::Result<(ExitStatus, Option<Duration>)> {
    use std::os::unix::process::ExitStatusExt;
    let pid = child.id() as libc::pid_t;
    let mut raw: libc::c_int = 0;
    // SAFETY: `rusage` is plain data for which all-zero bytes are a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: `raw` and `usage` are valid, writable and outlive the call.
        let reaped = unsafe { libc::wait4(pid, &mut raw, 0, &mut usage) };
        if reaped == pid {
            break;
        }
        if reaped == -1 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    let micros = |tv: libc::timeval| Duration::new(tv.tv_sec as u64, (tv.tv_usec as u32).saturating_mul(1000));
    Ok((
        ExitStatus::from_raw(raw),
        Some(micros(usage.ru_utime) + micros(usage.ru_stime)),
    ))
}

#[cfg(not(unix))]
fn reap(child: &mut Child) -> std::io::Result<(ExitStatus, Option<Duration>)> {
    child.wait().map(|status| (status, None))
}

/// The environment variable that overrides every kind's deadline for the process: an integer
/// number of seconds, `0` for none.
const TIMEOUT_ENV: &str = "POLY_TOOL_TIMEOUT_SECS";

/// The `POLY_TOOL_TIMEOUT_SECS` answer, parsed once for the process.
///
/// Every tool call reads it, and `std::env::var` takes the process-wide environment lock and
/// allocates; a run makes thousands of calls, so the value is parsed on the first one and kept.
/// The variable is process configuration: it cannot change under a running process in any way a
/// run has to observe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvTimeout {
    /// Unset, empty or not an integer: the kind's default applies.
    Default,
    /// `0`: no deadline.
    Unlimited,
    /// A deadline in seconds.
    Limit(Duration),
}

/// The budget of a `kind` call: the run's own replacement, else `POLY_TOOL_TIMEOUT_SECS` over the
/// kind's default.
fn budget_for(kind: ToolKind, config: Option<&ToolRunConfig>) -> ToolBudget {
    config
        .and_then(|config| config.budgets().get(kind))
        .unwrap_or_else(|| default_budget(kind))
}

/// The budget of a `kind` call under the process's [`TIMEOUT_ENV`] override.
fn default_budget(kind: ToolKind) -> ToolBudget {
    let default = kind.default_budget();
    default.with_timeout(effective_timeout(default.timeout, env_timeout()))
}

/// The deadline a kind's `default` takes under the process's environment override.
fn effective_timeout(default: Option<Duration>, env: EnvTimeout) -> Option<Duration> {
    match env {
        EnvTimeout::Default => default,
        EnvTimeout::Unlimited => None,
        EnvTimeout::Limit(limit) => Some(limit),
    }
}

/// `POLY_TOOL_TIMEOUT_SECS`, read and parsed once for the process.
fn env_timeout() -> EnvTimeout {
    static ENV_TIMEOUT: std::sync::OnceLock<EnvTimeout> = std::sync::OnceLock::new();
    *ENV_TIMEOUT.get_or_init(|| parse_timeout(std::env::var(TIMEOUT_ENV).ok().as_deref()))
}

/// `raw` as an [`EnvTimeout`]: an integer number of seconds (`0` means unlimited), else `Default`.
fn parse_timeout(raw: Option<&str>) -> EnvTimeout {
    match raw.and_then(|raw| raw.trim().parse::<u64>().ok()) {
        Some(0) => EnvTimeout::Unlimited,
        Some(secs) => EnvTimeout::Limit(Duration::from_secs(secs)),
        None => EnvTimeout::Default,
    }
}

/// Bytes a drain thread has captured so far, shared so a caller that stops
/// waiting can still take what arrived.
#[derive(Default)]
struct Sink {
    kept: Mutex<Vec<u8>>,
    overflowed: AtomicBool,
}

impl Sink {
    fn take(&self) -> (Vec<u8>, bool) {
        let kept = std::mem::take(&mut *self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        (kept, self.overflowed.load(Ordering::Relaxed))
    }
}

/// Run `command` as a `kind` call through the executor of the run on this thread, else locally.
///
/// The budget is the run's replacement for `kind`, else `POLY_TOOL_TIMEOUT_SECS`, else the kind's
/// default. A relative working directory is anchored at the run root before the executor sees the
/// call. The child CPU time the executor reports is noted on the calling thread.
pub(crate) fn run(
    command: &mut Command,
    tool: &str,
    stdin: Option<Arc<[u8]>>,
    kind: Budget,
) -> anyhow::Result<ToolOutput> {
    let config = ToolRunConfig::current();
    let budget = budget_for(kind, config.as_ref());
    anchor_at_run_root(command);
    // One span per tool call, so a trace shows which subprocess a slow run waited on and an
    // outbound `TRACEPARENT` names this call rather than the file or engine above it. The span
    // carries the tool and kind only: no path and no output ever reaches an exporter.
    let label = tool_label(tool);
    let span = tracing::info_span!(
        "tool",
        tool = label,
        kind = kind_label(kind),
        outcome = tracing::field::Empty
    );
    let _entered = span.enter();
    crate::propagation::inject(command);
    let started = Instant::now();
    let call = ToolInvocation::from_command(command, tool, stdin, kind, budget);
    let output = match config.as_ref().and_then(ToolRunConfig::executor) {
        Some(executor) => executor.run(&call),
        None => LocalProcess.run(&call),
    };
    let outcome = match &output {
        Ok(output) => {
            note_child(output.cpu);
            "ok"
        }
        Err(error) if error.downcast_ref::<TimedOut>().is_some() => "timeout",
        Err(_) => "failed",
    };
    span.record("outcome", outcome);
    crate::telemetry::tool(label, kind_label(kind), outcome, started.elapsed());
    output
}

/// The tool identity a span or metric may carry: the last path component.
///
/// Callers resolve a binary to a path (a pinned download, a configured location), and a path can
/// contain a home directory. Recording only the final component keeps the attribute bounded and
/// the privacy rule ("no span or metric carries a file path") true; the full path still starts
/// the process.
fn tool_label(tool: &str) -> &str {
    tool.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(tool)
}

/// The stable label a metrics attribute carries for a tool call kind.
fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::PerFile => "per_file",
        ToolKind::Probe => "probe",
        ToolKind::Unit => "unit",
    }
}

/// Starts each tool as a local child process in its own process group, under the call's budget,
/// registering the group so an interrupt can kill it. What a run uses when its context sets no
/// executor, and what an executor delegates to for the calls it lets through.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalProcess;

impl ToolExecutor for LocalProcess {
    fn run(&self, call: &ToolInvocation) -> anyhow::Result<ToolOutput> {
        run_for(&mut call.to_command(), &call.tool, call.stdin.clone(), call.budget)
    }
}

/// Start `command` where a `poly` child started in the run root would have
/// started it: in the root when the caller set no directory, and a relative
/// directory under the root (ADR 0073). Outside a rooted run it is untouched, so
/// the tool inherits the process working directory as before.
fn anchor_at_run_root(command: &mut Command) {
    let anchored = poly_engine_api::run_root::with(|root| {
        let root = root?;
        match command.get_current_dir() {
            None => Some(root.to_path_buf()),
            Some(dir) if dir.is_relative() => Some(root.join(dir)),
            Some(_) => None,
        }
    });
    if let Some(dir) = anchored {
        command.current_dir(dir);
    }
}

/// Run `command` with `stdin` fed from a dedicated thread while stdout and
/// stderr are drained on others, killing it after the budget's deadline.
///
/// stdin is written concurrently with draining so a tool that emits while it is
/// still reading cannot wedge both sides on full pipes. The child is reaped on its
/// own thread so the caller blocks on a channel, not a polling sleep.
// poly: allow[function-too-long] child lifecycle must stay in one scope so every exit path reaps it
pub(crate) fn run_for(
    command: &mut Command,
    tool: &str,
    stdin: Option<Arc<[u8]>>,
    budget: ToolBudget,
) -> anyhow::Result<ToolOutput> {
    poly_config::run_context::check_stopped().map_err(anyhow::Error::new)?;
    anchor_at_run_root(command);
    let timeout = budget.timeout;
    command
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().with_context(|| format!("failed to spawn '{tool}'"))?;
    let pid = child.id();
    children::register(pid);
    let writer = match stdin {
        Some(bytes) => match child.stdin.take() {
            Some(mut pipe) => {
                let (done, finished) = channel();
                std::thread::spawn(move || {
                    let _ = done.send(pipe.write_all(&bytes));
                });
                Some(finished)
            }
            None => {
                children::kill_group(pid);
                children::unregister(pid);
                anyhow::bail!("'{tool}' stdin pipe was not created");
            }
        },
        None => None,
    };
    let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
        children::kill_group(pid);
        children::unregister(pid);
        anyhow::bail!("'{tool}' output pipes were not created");
    };
    let (stdout, stdout_done) = spawn_drain(out_pipe, budget.stdout_cap);
    let (stderr, stderr_done) = spawn_drain(err_pipe, STDERR_CAP);
    let (exited, reaped) = channel();
    std::thread::spawn(move || {
        let _ = exited.send(reap(&mut child));
    });
    let control = poly_config::run_context::pinned_control();
    let (status, cpu) = match wait_reaped(&reaped, timeout, control.as_ref()) {
        Ok(waited) => {
            children::unregister(pid);
            waited.with_context(|| format!("waiting for '{tool}'"))?
        }
        Err(WaitEnd::TimedOut) => {
            children::kill_group(pid);
            if let Ok(Ok((_, cpu))) = reaped.recv() {
                note_child(cpu);
            }
            children::unregister(pid);
            return Err(anyhow::Error::new(TimedOut::new(tool, timeout.unwrap_or_default())));
        }
        Err(WaitEnd::Stopped(reason)) => {
            if let Some(control) = &control {
                children::kill_run(control);
            }
            children::kill_group(pid);
            if let Ok(Ok((_, cpu))) = reaped.recv() {
                note_child(cpu);
            }
            children::unregister(pid);
            return Err(anyhow::Error::new(reason));
        }
        Err(WaitEnd::Lost) => {
            children::unregister(pid);
            anyhow::bail!("lost track of '{tool}' while waiting for it");
        }
    };

    Pipes {
        writer,
        stdout,
        stdout_done,
        stderr,
        stderr_done,
    }
    .collect(tool, status, cpu, budget.stdout_cap)
    // The child is reaped, so it counts even though its output is refused; `run` notes only a success.
    .inspect_err(|_| note_child(cpu))
}

/// How long the wait for a tool wakes to look at the run's [`RunControl`].
const STOP_POLL: Duration = Duration::from_millis(25);

/// What the reaper thread reports for a child it waited for.
type Reaped = std::io::Result<(ExitStatus, Option<Duration>)>;

/// Why waiting for a tool ended without its exit status.
enum WaitEnd {
    TimedOut,
    Stopped(Stopped),
    Lost,
}

/// Wait for the reaper, for at most `timeout` (`None`: forever), waking every [`STOP_POLL`] to
/// look at `control` when the run has one. Without a control it is one blocking receive.
fn wait_reaped(
    reaped: &Receiver<Reaped>,
    timeout: Option<Duration>,
    control: Option<&RunControl>,
) -> Result<Reaped, WaitEnd> {
    let limit_at = timeout.and_then(|limit| Instant::now().checked_add(limit));
    loop {
        if let Some(control) = control {
            control.check().map_err(WaitEnd::Stopped)?;
        }
        let slice = match (limit_at, control) {
            (None, None) => return reaped.recv().map_err(|_| WaitEnd::Lost),
            (Some(at), None) => left(at),
            (Some(at), Some(_)) => left(at).min(STOP_POLL),
            (None, Some(_)) => STOP_POLL,
        };
        match reaped.recv_timeout(slice) {
            Ok(waited) => return Ok(waited),
            Err(RecvTimeoutError::Disconnected) => return Err(WaitEnd::Lost),
            Err(RecvTimeoutError::Timeout) if control.is_none() || limit_at.is_some_and(|at| Instant::now() >= at) => {
                return Err(WaitEnd::TimedOut);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The threads attached to a finished tool's pipes.
struct Pipes {
    writer: Option<Receiver<std::io::Result<()>>>,
    stdout: Arc<Sink>,
    stdout_done: Receiver<()>,
    stderr: Arc<Sink>,
    stderr_done: Receiver<()>,
}

impl Pipes {
    /// Gather what the pipes hold, waiting at most [`DRAIN_GRACE`] for stragglers.
    fn collect(
        self,
        tool: &str,
        status: ExitStatus,
        cpu: Option<Duration>,
        stdout_cap: usize,
    ) -> anyhow::Result<ToolOutput> {
        let grace = Instant::now() + DRAIN_GRACE;
        let mut incomplete = false;
        let stdin_error = self
            .writer
            .and_then(|finished| match finished.recv_timeout(left(grace)) {
                Ok(result) => result.err(),
                Err(_) => {
                    incomplete = true;
                    None
                }
            });
        incomplete |= self.stdout_done.recv_timeout(left(grace)).is_err();
        incomplete |= self.stderr_done.recv_timeout(left(grace)).is_err();
        let (stdout, overflowed) = self.stdout.take();
        let (stderr, _) = self.stderr.take();
        if overflowed {
            anyhow::bail!("'{tool}' wrote more than {} MiB to stdout", stdout_cap >> 20);
        }
        let mut output = ToolOutput::new(status, stdout, stderr);
        output.stdin_error = stdin_error;
        output.drain_incomplete = incomplete;
        output.cpu = cpu;
        Ok(output)
    }
}

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Drain `pipe` on its own thread into a shared [`Sink`]; the receiver fires at EOF.
fn spawn_drain(pipe: impl Read + Send + 'static, cap: usize) -> (Arc<Sink>, Receiver<()>) {
    let sink = Arc::new(Sink::default());
    let (done, finished) = channel();
    let shared = Arc::clone(&sink);
    std::thread::spawn(move || {
        drain(pipe, cap, &shared);
        let _ = done.send(());
    });
    (sink, finished)
}

/// Read to EOF keeping at most `cap` bytes; the rest is read and dropped so the
/// child never blocks on a full pipe, and the sink records whether anything was dropped.
fn drain(mut pipe: impl Read, cap: usize, sink: &Sink) {
    let mut chunk = [0u8; 32 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut kept = sink.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
                if read > room {
                    sink.overflowed.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Shell-script stand-ins for tools, shared by engine tests.
#[cfg(all(test, unix))]
pub(crate) mod fake_tool {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// Write an executable `/bin/sh` script `name` with `body` into `dir`.
    pub(crate) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::fake_tool::script;
    use super::*;
    use poly_engine_api::tool_executor::DEFAULT_STDOUT_CAP;

    #[test]
    #[cfg(unix)]
    fn the_child_sees_the_trace_context_of_the_calling_span() {
        const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";
        // The provider is process-wide and first-install-wins. `propagation`'s test installs the
        // same answer, so whichever test runs first leaves both correct.
        crate::propagation::install(|| Some((TRACEPARENT.to_owned(), None)));
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = script(dir.path(), "traceparent", "printf '%s' \"$TRACEPARENT\"");
        let out = run(&mut Command::new(&tool), "traceparent", None, Budget::PerFile).expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout), TRACEPARENT);
    }

    #[test]
    fn a_child_whose_output_is_refused_is_still_counted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = script(dir.path(), "chatty", "printf '%064d' 0");
        let budget = ToolBudget::new(Some(Duration::from_secs(10)), 16);
        let before = thread_child_usage().spawns;
        run_for(&mut Command::new(&tool), "chatty", None, budget).expect_err("stdout is over its cap");
        assert_eq!(thread_child_usage().spawns, before + 1);
    }

    #[test]
    fn a_resolved_binary_path_is_reduced_to_its_name() {
        assert_eq!(tool_label("shellcheck"), "shellcheck");
        assert_eq!(tool_label("/home/me/.cache/poly/bin/shellcheck"), "shellcheck");
        assert_eq!(tool_label(r"C:\Users\me\poly\shellcheck.exe"), "shellcheck.exe");
        // A trailing separator must not yield an empty identity.
        assert_eq!(tool_label("/opt/poly/bin/"), "bin");
    }

    #[test]
    #[cfg(unix)]
    fn a_resolved_binary_path_never_reaches_the_telemetry_event() {
        use std::sync::{Arc, Mutex};

        use tracing::Subscriber;
        use tracing::field::{Field, Visit};
        use tracing_subscriber::Layer;
        use tracing_subscriber::layer::Context;
        use tracing_subscriber::prelude::*;

        /// One event's text fields.
        type EventFields = Vec<(String, String)>;

        /// The text fields of every event on the telemetry target, grouped per event.
        #[derive(Clone, Default)]
        struct TelemetryEvents(Arc<Mutex<Vec<EventFields>>>);

        impl<S: Subscriber> Layer<S> for TelemetryEvents {
            fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
                if event.metadata().target() != crate::telemetry::TARGET {
                    return;
                }
                #[derive(Default)]
                struct Fields(Vec<(String, String)>);
                impl Visit for Fields {
                    fn record_str(&mut self, field: &Field, value: &str) {
                        self.0.push((field.name().to_owned(), value.to_owned()));
                    }
                    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                        self.0.push((field.name().to_owned(), format!("{value:?}")));
                    }
                }
                let mut fields = Fields::default();
                event.record(&mut fields);
                // Sibling tests emit events too, so the collector must not panic under a lock.
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(fields.0);
            }
        }

        let events = TelemetryEvents::default();
        // Process-wide, not `with_default`: a scoped subscriber is invisible to the callsite
        // interest cache, and sibling tests emitting this event on other threads would then turn
        // it off at random. No other test in this binary installs one.
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(events.clone()))
            .expect("the test installs the process subscriber");
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = script(dir.path(), "poly-privacy-probe", "exit 0");
        let path = tool.to_str().expect("utf-8 path");
        run(&mut Command::new(&tool), path, None, Budget::PerFile).expect("run");

        let events = events
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let recorded = events
            .iter()
            .flat_map(|event| event.iter())
            .find(|(name, value)| name == "tool" && value.contains("poly-privacy-probe"))
            .map(|(_, value)| value.as_str())
            .expect("the run's event names the tool");
        assert_eq!(
            recorded, "poly-privacy-probe",
            "the event carries the binary name, not its path"
        );
    }

    #[test]
    #[cfg(unix)]
    fn child_usage_counts_the_spawn_on_the_waiting_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = script(dir.path(), "tool", "exit 0");
        let before = thread_child_usage();
        run(&mut Command::new(&tool), "tool", None, Budget::PerFile).expect("run");
        let after = thread_child_usage();
        assert_eq!(after.spawns, before.spawns + 1);
        assert!(after.cpu.is_some(), "wait4 reports child CPU on unix");
    }

    const SHORT: ToolBudget = ToolBudget::new(Some(Duration::from_millis(300)), DEFAULT_STDOUT_CAP);
    const LONG: ToolBudget = ToolBudget::new(Some(Duration::from_secs(10)), DEFAULT_STDOUT_CAP);

    #[test]
    fn a_hung_tool_is_killed_at_the_deadline() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "hang", "sleep 30");
        let started = Instant::now();
        let err = run_for(&mut Command::new(&tool), "hang", None, SHORT).expect_err("must time out");
        assert!(err.downcast_ref::<TimedOut>().is_some(), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn stderr_and_status_are_captured() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "bad", "echo 'bad key' >&2; exit 2");
        let out = run_for(&mut Command::new(&tool), "bad", None, LONG).expect("runs");
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(out.stderr_first_line(), "bad key");
        assert!(format!("{:#}", out.failure("bad")).contains("status 2: bad key"));
        assert!(!out.drain_incomplete);
    }

    #[test]
    fn stdout_beyond_the_cap_is_dropped_and_flagged() {
        let sink = Sink::default();
        drain(&b"abcdefgh"[..], 5, &sink);
        let (kept, overflowed) = sink.take();
        assert_eq!(kept, b"abcde");
        assert!(overflowed);
    }

    #[test]
    fn a_leftover_process_holding_the_pipes_does_not_hang_the_run() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "daemon", "echo hello; sleep 30 &\nexit 0");
        let started = Instant::now();
        let out = run_for(&mut Command::new(&tool), "daemon", None, LONG).expect("runs");
        assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello\n");
        assert!(out.drain_incomplete);
    }

    #[test]
    fn no_deadline_waits_for_the_tool_and_stdin_round_trips() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "cat", "cat");
        let input: Arc<[u8]> = Arc::from(&b"abc"[..]);
        let out = run_for(&mut Command::new(&tool), "cat", Some(input), LONG.with_timeout(None)).expect("runs");
        assert_eq!(out.stdout, b"abc");
    }

    #[test]
    fn the_env_value_overrides_every_kinds_default_deadline() {
        for kind in [Budget::PerFile, Budget::Probe, Budget::Unit] {
            let default = kind.default_budget().timeout;
            assert_eq!(effective_timeout(default, EnvTimeout::Default), default);
            assert_eq!(
                effective_timeout(default, EnvTimeout::Limit(Duration::from_secs(7))),
                Some(Duration::from_secs(7))
            );
            assert_eq!(effective_timeout(default, EnvTimeout::Unlimited), None);
        }
        assert_eq!(parse_timeout(Some(" 7 ")), EnvTimeout::Limit(Duration::from_secs(7)));
        assert_eq!(
            parse_timeout(Some("0")),
            EnvTimeout::Unlimited,
            "0 disables the deadline"
        );
        assert_eq!(
            parse_timeout(Some("soon")),
            EnvTimeout::Default,
            "a malformed value keeps the default"
        );
        assert_eq!(
            parse_timeout(Some("-3")),
            EnvTimeout::Default,
            "a negative value keeps the default"
        );
        assert_eq!(parse_timeout(None), EnvTimeout::Default);
    }

    /// The environment is read once, not once per tool call: a budget asked for after the first
    /// one is answered from the same parsed value.
    #[test]
    fn the_env_override_is_read_once_per_process() {
        let first = env_timeout();
        assert_eq!(env_timeout(), first, "the parsed value is memoised");
        assert_eq!(
            default_budget(Budget::PerFile).timeout,
            effective_timeout(Budget::PerFile.default_budget().timeout, first)
        );
    }

    #[test]
    fn a_huge_timeout_is_clamped_to_no_deadline_instead_of_panicking() {
        let huge = parse_timeout(Some("18446744073709551615"));
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "quick", "echo ok");
        let out = run_for(
            &mut Command::new(&tool),
            "quick",
            None,
            LONG.with_timeout(effective_timeout(None, huge)),
        )
        .expect("runs");
        assert_eq!(out.stdout, b"ok\n");
    }

    fn context_with(control: RunControl) -> Arc<poly_config::RunContext> {
        Arc::new(
            poly_config::RunContext::builder(poly_config::trust::TrustMode::Unenforced)
                .control(control)
                .build(),
        )
    }

    #[test]
    fn cancelling_the_run_kills_its_tool_and_reports_cancelled() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "hang", "sleep 30");
        let control = RunControl::default();
        let context = context_with(control.clone());
        let canceller = std::thread::spawn({
            let control = control.clone();
            move || {
                std::thread::sleep(Duration::from_millis(150));
                control.cancel();
            }
        });
        let started = Instant::now();
        let err = {
            let _entered = context.enter();
            run_for(&mut Command::new(&tool), "hang", None, LONG).expect_err("must stop")
        };
        canceller.join().expect("canceller");
        assert_eq!(err.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled), "{err:#}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the tool was not left to run out"
        );
    }

    #[test]
    fn a_deadline_stops_the_runs_tool_with_deadline_exceeded() {
        let dir = tempfile::tempdir().expect("dir");
        let tool = script(dir.path(), "hang", "sleep 30");
        let control = RunControl::default().with_deadline(Instant::now() + Duration::from_millis(150));
        let context = context_with(control);
        let _entered = context.enter();
        let err = run_for(&mut Command::new(&tool), "hang", None, LONG).expect_err("must stop");
        assert_eq!(
            err.downcast_ref::<Stopped>(),
            Some(&Stopped::DeadlineExceeded),
            "{err:#}"
        );
    }

    #[test]
    fn a_stopped_run_does_not_start_another_tool() {
        let dir = tempfile::tempdir().expect("dir");
        let marker = dir.path().join("ran");
        let tool = script(dir.path(), "touch", &format!("touch {}", marker.display()));
        let control = RunControl::default();
        control.cancel();
        let context = context_with(control);
        let _entered = context.enter();
        let err = run_for(&mut Command::new(&tool), "touch", None, LONG).expect_err("must stop");
        assert_eq!(err.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled));
        assert!(!marker.exists(), "the tool was spawned");
    }

    #[test]
    fn stopping_one_run_leaves_a_concurrent_runs_tool_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let slow = script(dir.path(), "slow", "sleep 1; echo survived");
        let hang = script(dir.path(), "hang", "sleep 30");
        let (stopped, spared) = (RunControl::default(), RunControl::default());
        let survivor = std::thread::spawn({
            let context = context_with(spared);
            move || {
                let _entered = context.enter();
                run_for(&mut Command::new(&slow), "slow", None, LONG)
            }
        });
        let victim = std::thread::spawn({
            let context = context_with(stopped.clone());
            move || {
                let _entered = context.enter();
                run_for(&mut Command::new(&hang), "hang", None, LONG)
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        stopped.cancel();
        let err = victim.join().expect("victim").expect_err("stopped run");
        assert_eq!(err.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled));
        let out = survivor
            .join()
            .expect("survivor")
            .expect("the other run's tool finishes");
        assert_eq!(out.stdout, b"survived\n");
    }
}
