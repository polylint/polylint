//! The error a [`RunService`](crate::RunService) call can fail with.

use std::error::Error as StdError;
use std::fmt;

use tokio::task::JoinError;

/// What a service call failed on.
///
/// `#[non_exhaustive]`: a later release may add a variant, so match with a `_` arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The run itself failed: an invalid config, a missing path, a blocked component, an engine
    /// selection nothing answers to, or anything else the SDK reports. A stopped run maps here
    /// too, though no `tower` layer can stop this adapter's control while its future is alive.
    Run(polylint_sdk::Error),
    /// The wire request names an option this adapter cannot map onto the SDK's requests.
    ///
    /// It is refused instead of ignored: dropping an option would report on less than the caller
    /// asked for while looking like a completed run.
    Unsupported {
        /// The wire request field, as it is spelled in the JSON body.
        option: &'static str,
    },
    /// The blocking task did not report a result — it panicked, or the runtime cancelled it.
    ///
    /// [`Error::is_cancelled`] tells the two apart, and the payload's own display names the panic
    /// message or the cancellation.
    Join(JoinError),
    /// The finished run could not be rendered into a [`RunReply`](poly_frontend_api::wire::RunReply).
    ///
    /// A render failure is an error, never an empty document: a caller cannot tell an empty
    /// document from a clean run.
    Reply(String),
}

impl Error {
    pub(crate) fn unsupported(option: &'static str) -> Self {
        Self::Unsupported { option }
    }

    pub(crate) fn join(error: JoinError) -> Self {
        Self::Join(error)
    }

    pub(crate) fn reply(message: String) -> Self {
        Self::Reply(message)
    }

    /// Whether the blocking task was cancelled by its runtime rather than panicking.
    ///
    /// A cancelled task is the runtime going away under a call in flight; a panic is the run
    /// itself failing. Neither reports a run result, but a host logs them differently.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Join(error) if error.is_cancelled())
    }
}

impl From<polylint_sdk::Error> for Error {
    fn from(error: polylint_sdk::Error) -> Self {
        Self::Run(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(error) => write!(formatter, "{error}"),
            Self::Unsupported { option } => write!(
                formatter,
                "the `{option}` run option is not supported by the tower service adapter"
            ),
            Self::Join(error) => write!(formatter, "the blocking run did not complete: {error}"),
            Self::Reply(message) => write!(formatter, "failed to render the run reply: {message}"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Run(error) => Some(error),
            Self::Join(error) => Some(error),
            Self::Unsupported { .. } | Self::Reply(_) => None,
        }
    }
}
