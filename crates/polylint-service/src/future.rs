//! The future one service call returns, and the guard that cancels a dropped run.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use poly_frontend_api::wire::RunReply;
use polylint_sdk::RunControl;
use tokio::task::JoinHandle;

use crate::error::Error;

/// A call in flight: the blocking task that runs it and the guard that cancels it if it is
/// abandoned.
///
/// The task is started by `Service::call`, before this future is polled, so dropping the future
/// without polling it still stops the run.
#[derive(Debug)]
pub struct RunFuture {
    state: State,
}

#[derive(Debug)]
enum State {
    Running {
        handle: JoinHandle<Result<RunReply, Error>>,
        cancel: CancelOnDrop,
    },
    Done(Option<Result<RunReply, Error>>),
}

impl RunFuture {
    pub(crate) fn spawned(handle: JoinHandle<Result<RunReply, Error>>, control: RunControl) -> Self {
        Self {
            state: State::Running {
                handle,
                cancel: CancelOnDrop::new(control),
            },
        }
    }

    pub(crate) fn failed(error: Error) -> Self {
        Self {
            state: State::Done(Some(Err(error))),
        }
    }
}

impl Future for RunFuture {
    type Output = Result<RunReply, Error>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match &mut this.state {
            State::Done(result) => Poll::Ready(result.take().expect("RunFuture polled after completion")),
            State::Running { handle, cancel } => match Pin::new(handle).poll(context) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(joined) => {
                    // The task reported its result, so the run is over: dropping the future now
                    // must not cancel anything.
                    cancel.disarm();
                    Poll::Ready(match joined {
                        Ok(result) => result,
                        Err(error) => Err(Error::join(error.to_string())),
                    })
                }
            },
        }
    }
}

/// Cancels the run's control when dropped, unless the run already completed.
#[derive(Debug)]
pub(crate) struct CancelOnDrop {
    control: Option<RunControl>,
}

impl CancelOnDrop {
    fn new(control: RunControl) -> Self {
        Self { control: Some(control) }
    }

    /// The run completed: a later drop must not cancel it.
    fn disarm(&mut self) {
        self.control = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(control) = self.control.take() {
            control.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use polylint_sdk::{RunControl, Stopped};

    use super::CancelOnDrop;

    #[test]
    fn a_dropped_guard_cancels_the_run() {
        let control = RunControl::default();
        let guard = CancelOnDrop::new(control.clone());
        drop(guard);
        assert_eq!(control.check(), Err(Stopped::Cancelled));
    }

    #[test]
    fn a_disarmed_guard_leaves_a_completed_run_alone() {
        let control = RunControl::default();
        let mut guard = CancelOnDrop::new(control.clone());
        guard.disarm();
        drop(guard);
        assert_eq!(control.check(), Ok(()));
    }
}
