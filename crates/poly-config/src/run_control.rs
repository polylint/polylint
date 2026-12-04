//! Cooperative cancellation and a deadline for one run, with the process groups the run started.
//!
//! A run cannot be stopped from outside by abandoning its thread: the thread keeps consuming CPU
//! and can still write `--fix` edits. A [`RunControl`] is the handle a host keeps to stop it. The
//! run reads it between files, between phases, before every write and while it waits for a tool
//! (ADR 0100), and answers a stop with [`Stopped`].
//!
//! The handle is an atomic flag and an optional deadline, not an async token, so the crates below
//! the runner need no async runtime; an async host bridges the two (see
//! [`RunControl::cancel`]). It lives here, beside [`RunContext`](crate::RunContext) which carries
//! it, and `poly-engine-api` re-exports it for the engines.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Why a run was told to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Stopped {
    /// [`RunControl::cancel`] was called.
    Cancelled,
    /// The deadline set with [`RunControl::with_deadline`] has passed.
    DeadlineExceeded,
}

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "the run was cancelled",
            Self::DeadlineExceeded => "the run's deadline was exceeded",
        })
    }
}

impl std::error::Error for Stopped {}

/// How many files a stopped run had examined, attached as context to the [`Stopped`] error.
///
/// Recover both from an `anyhow::Error` with `downcast_ref`:
///
/// ```
/// use poly_config::run_control::{FilesExamined, RunControl, Stopped};
///
/// let control = RunControl::default();
/// control.cancel();
/// let error = anyhow::Error::new(control.check().unwrap_err()).context(FilesExamined(3));
/// assert_eq!(error.downcast_ref::<Stopped>(), Some(&Stopped::Cancelled));
/// assert_eq!(error.downcast_ref::<FilesExamined>(), Some(&FilesExamined(3)));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesExamined(pub usize);

impl fmt::Display for FilesExamined {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "run stopped after examining {} file(s)", self.0)
    }
}

/// The error of a run that stopped: [`Stopped`] downcastable from it, with [`FilesExamined`] as
/// its context.
#[must_use]
pub fn stopped_after(reason: Stopped, examined: usize) -> anyhow::Error {
    anyhow::Error::new(reason).context(FilesExamined(examined))
}

/// The handle that stops one run. Cheap to clone; every clone shares the cancel flag and the
/// run's process groups, while a deadline belongs to the clone it was set on.
///
/// The default control never stops. Hand one to a run through
/// [`RunContextBuilder::control`](crate::run_context::RunContextBuilder::control).
///
/// A host that wraps a run in a future which can be dropped (a `tower` timeout, a client
/// disconnect) holds a guard that calls [`RunControl::cancel`] on drop: dropping the future does
/// nothing to the blocking run on its own.
#[derive(Debug, Clone, Default)]
pub struct RunControl {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
    groups: Arc<Mutex<BTreeSet<u32>>>,
}

impl RunControl {
    /// Ask the run to stop. Idempotent, and callable from any thread.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// This control with a deadline: once `at` has passed [`check`](Self::check) answers
    /// [`Stopped::DeadlineExceeded`]. A deadline already past stops the run before its first file.
    #[must_use]
    pub fn with_deadline(mut self, at: Instant) -> Self {
        self.deadline = Some(at);
        self
    }

    /// The deadline this clone was given, if any. A host that starts a subprocess for the run
    /// uses it to bound that process's own timeout (ADR 0100, ADR 0111).
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Whether the run should stop, and why. Cancellation wins over the deadline. One atomic load
    /// when no deadline is set.
    ///
    /// # Errors
    ///
    /// [`Stopped::Cancelled`] or [`Stopped::DeadlineExceeded`].
    pub fn check(&self) -> Result<(), Stopped> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Stopped::Cancelled);
        }
        match self.deadline {
            Some(at) if Instant::now() >= at => Err(Stopped::DeadlineExceeded),
            _ => Ok(()),
        }
    }

    /// Record the process group led by `pid` as started by this run.
    pub fn register_group(&self, pid: u32) {
        self.groups().insert(pid);
    }

    /// Forget `pid`; call once its owner has waited for it.
    pub fn unregister_group(&self, pid: u32) {
        self.groups().remove(&pid);
    }

    /// Take every process group this run has registered, for the caller to kill. Only this run's:
    /// the groups of a concurrent run are held by its own control.
    #[must_use]
    pub fn take_groups(&self) -> BTreeSet<u32> {
        std::mem::take(&mut *self.groups())
    }

    fn groups(&self) -> MutexGuard<'_, BTreeSet<u32>> {
        self.groups.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
