//! The typed error every call into the facade returns.
//!
//! `poly-core` and everything under it answer with `anyhow::Result`, which a caller can only read
//! as text. This module is the one place that turns those failures into a closed, matchable set:
//! it inspects the source types where a layer below still carries one (`std::io::Error`, a TOML parse
//! error, a run stop, a typed engine-selection error) and keeps one honest catch-all
//! ([`Error::Run`]) for what it cannot classify yet. `anyhow` itself never appears in the public
//! API.

use std::error::Error as StdError;
use std::fmt;
use std::io::ErrorKind;
use std::path::PathBuf;

use poly_config::Stopped;

/// What a [`Linter`](crate::Linter) call failed on.
///
/// `#[non_exhaustive]`: a later release may add a variant, so match with a `_` arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A `poly.toml` — the request's explicit file, a discovered one, or one that a run's
    /// hierarchical resolution reached — did not parse or merge.
    Config {
        /// The failure as the config layer reported it, with the file it names.
        message: String,
        /// The underlying parse or merge error, when one was preserved.
        source: Option<Box<dyn StdError + Send + Sync>>,
    },
    /// A path the request named does not exist.
    ///
    /// The run refuses rather than checking the paths that do exist: a report over a subset of
    /// what was asked for is a green result that verified less than it claims.
    Paths {
        /// Every named path that is missing, in the order given.
        missing: Vec<PathBuf>,
    },
    /// A downloadable engine component the run needed is unavailable, and the run's policy makes
    /// that a failure rather than a skip (`[components] on_missing = "skip"` turns it into skips).
    Component {
        /// The component's name, as the index and `poly components` name it.
        id: String,
        /// Why it could not be used: offline, not installed, a failed download or verification.
        message: String,
    },
    /// The run could not plan an engine it was asked for: a name in `only`/`skip` that nothing
    /// answers to, or a host-supplied engine source that collided with another engine.
    Engine {
        /// The engine's name, as the caller spelled it.
        engine: String,
        /// The file the failure concerns, when it is about one. A plan-level failure names none.
        path: Option<PathBuf>,
        /// The failure as the planning layer reported it.
        message: String,
        /// The typed engine error, when a layer below preserved one.
        source: Option<Box<dyn StdError + Send + Sync>>,
    },
    /// A file could not be read: a config, a source file, or an engine's own input.
    ///
    /// A config file that cannot be *read* is an `Io` error, while one that reads but does not
    /// parse or merge is [`Error::Config`].
    Io {
        /// The operating system's description of the failure.
        message: String,
        /// The `std::io::ErrorKind`, for a caller that branches on it.
        kind: ErrorKind,
    },
    /// The run was stopped through its [`RunControl`](crate::RunControl), or its deadline passed.
    Stopped(Stopped),
    /// Anything else the run failed on before it could check a file, kept as reported.
    ///
    /// A variant is only ever added here when no layer below still carries a type that names the
    /// failure more precisely.
    Run {
        /// The whole failure, with its context chain flattened into one message.
        message: String,
        /// The failure itself, so [`source`](StdError::source) walks what the run saw.
        source: Box<dyn StdError + Send + Sync>,
    },
}

impl Error {
    /// `error`, classified as a configuration failure.
    pub(crate) fn config(error: anyhow::Error) -> Self {
        Self::Config {
            message: format!("{error:#}"),
            source: Some(Box::new(Cause(error))),
        }
    }

    /// A request naming paths that do not exist.
    pub(crate) fn paths(missing: Vec<PathBuf>) -> Self {
        Self::Paths { missing }
    }

    /// A component the run needed and could not use.
    pub(crate) fn component(id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Component {
            id: id.into(),
            message: message.into(),
        }
    }

    /// A run-level failure, classified from the source types it preserved.
    pub(crate) fn run(error: anyhow::Error) -> Self {
        if let Some(stopped) = find::<Stopped>(&error) {
            return Self::Stopped(*stopped);
        }
        if let Some(unknown) = find::<poly_core::UnknownEngine>(&error) {
            return Self::Engine {
                engine: unknown.names.first().cloned().unwrap_or_default(),
                path: None,
                message: format!("{error:#}"),
                source: Some(Box::new(Cause(error))),
            };
        }
        if let Some(collision) = find::<poly_core::EngineSourceError>(&error) {
            let poly_core::EngineSourceError::Collision { engine, .. } = collision;
            return Self::Engine {
                engine: engine.clone(),
                path: None,
                message: format!("{error:#}"),
                source: Some(Box::new(Cause(error))),
            };
        }
        if let Some(io) = find::<std::io::Error>(&error) {
            return Self::Io {
                message: format!("{error:#}"),
                kind: io.kind(),
            };
        }
        if find::<toml::de::Error>(&error).is_some() {
            return Self::config(error);
        }
        Self::Run {
            message: format!("{error:#}"),
            source: Box::new(Cause(error)),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config { message, .. } => write!(f, "invalid configuration: {message}"),
            Self::Paths { missing } => {
                write!(
                    f,
                    "{} path(s) do not exist: {}",
                    missing.len(),
                    missing
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            Self::Component { id, message } => write!(f, "component `{id}` is unavailable: {message}"),
            Self::Engine {
                engine, path, message, ..
            } => match path {
                Some(path) => write!(f, "engine `{engine}` failed on {}: {message}", path.display()),
                None => write!(f, "engine `{engine}`: {message}"),
            },
            Self::Io { message, .. } => write!(f, "i/o error: {message}"),
            Self::Stopped(stopped) => write!(f, "{stopped}"),
            Self::Run { message, .. } => write!(f, "the run failed: {message}"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Stopped(stopped) => Some(stopped),
            Self::Config { source, .. } | Self::Engine { source, .. } => {
                source.as_deref().map(|error| error as &(dyn StdError + 'static))
            }
            Self::Run { source, .. } => Some(source.as_ref()),
            Self::Paths { .. } | Self::Component { .. } | Self::Io { .. } => None,
        }
    }
}

/// The first `T` in `error`'s context chain.
fn find<T: StdError + 'static>(error: &anyhow::Error) -> Option<&T> {
    error.chain().find_map(|cause| cause.downcast_ref::<T>())
}

/// An `anyhow::Error` behind a `std::error::Error` impl, so the facade can expose it as a `source`
/// without making `anyhow` part of its public surface.
#[derive(Debug)]
struct Cause(anyhow::Error);

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl StdError for Cause {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.source()
    }
}
