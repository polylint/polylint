//! The error a [`RunService`](crate::RunService) call can fail with.

use std::error::Error as StdError;
use std::fmt;

/// What a service call failed on.
///
/// `#[non_exhaustive]`: a later release may add a variant, so match with a `_` arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The run itself failed: an invalid config, a missing path, a blocked component, a stopped
    /// run, an engine selection nothing answers to, or anything else the SDK reports.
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
    Join(String),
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

    pub(crate) fn join(message: String) -> Self {
        Self::Join(message)
    }

    pub(crate) fn reply(message: String) -> Self {
        Self::Reply(message)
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
            Self::Join(message) => write!(formatter, "the blocking run did not complete: {message}"),
            Self::Reply(message) => write!(formatter, "failed to render the run reply: {message}"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Run(error) => Some(error),
            Self::Unsupported { .. } | Self::Join(_) | Self::Reply(_) => None,
        }
    }
}
