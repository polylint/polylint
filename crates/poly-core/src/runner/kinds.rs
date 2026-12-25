//! The machine `kind` carried beside every skip, degraded tool and error reason (ADR 0089).
//!
//! The reasons stay prose for people. A consumer that has to decide what to do with a skipped file
//! reads the `kind` instead of matching message prefixes, so the prefixes are an implementation
//! detail of this module: [`SkipKind::of`] is the one place that maps a reason back to the
//! constant that produced it. Each set is closed and part of the document's schema; adding a value
//! follows the schema policy.

use std::path::PathBuf;

use serde::Serialize;

use super::degraded::{DegradedTool, MISSING_TOOL_REASON};
use super::skips::{
    BINARY_SKIP, COMPONENT_MISSING_SKIP_PREFIX, COMPONENT_REASON_ESCAPE, DISABLED_SKIP_PREFIX, FILTERED_LINT_SKIP,
    FILTERED_SKIP, GENERATED_SKIP, LOCKFILE_SKIP, NO_ENGINE_SKIP, NO_LINT_RULES_SKIP_PREFIX,
    ONLY_SELECTS_NOTHING_SKIP_PREFIX, QUALITY_ONLY_SKIP_SUFFIX, SkippedFile, TOO_LARGE_SKIP_PREFIX,
};
use super::types::{FormatError, LintError};
use crate::language::Language;

/// Why a file was not inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkipKind {
    /// A path the caller named that no engine covers ([`NO_ENGINE_SKIP`]).
    NoEngine,
    /// `--only` / `--skip` deselected every engine for the file, or `--skip` removed its language lint
    /// engines while other engines still ran; their findings are in `results`.
    Filtered,
    /// `enabled = false` switched off every engine for the file ([`DISABLED_SKIP_PREFIX`]).
    EnginesDisabled,
    /// Poly holds no lint rules for the file's language ([`NO_LINT_RULES_SKIP_PREFIX`]).
    NoLintRules,
    /// The quality metric tier measured the file and nothing else lints its language.
    QualityOnly,
    /// A machine-generated file `[discovery] generated = false` kept out ([`GENERATED_SKIP`]).
    Generated,
    /// A hash-stamped generated file whose rewrite `--fix-generated` would allow.
    HashStamped,
    /// The file is not valid UTF-8, so text linting or formatting did not run.
    InvalidUtf8,
    /// A binary file ([`BINARY_SKIP`]).
    Binary,
    /// A file above `[discovery] max_file_size` ([`TOO_LARGE_SKIP_PREFIX`]).
    FileTooLarge,
    /// A package-manager lock file ([`LOCKFILE_SKIP`]).
    Lockfile,
    /// `--only` selected an engine that has nothing to do here.
    Withdrawn,
    /// A downloadable component the file needs is not installed.
    ComponentMissing,
    /// A reason an engine or project check wrote itself; read the `reason` text.
    Other,
}

impl SkipKind {
    /// The kind of the skip `reason`, from the constants that produce each reason.
    #[must_use]
    pub fn of(reason: &str) -> Self {
        let starts = |prefix: &str| reason.starts_with(prefix);
        match reason {
            NO_ENGINE_SKIP => Self::NoEngine,
            FILTERED_SKIP => Self::Filtered,
            GENERATED_SKIP => Self::Generated,
            BINARY_SKIP => Self::Binary,
            LOCKFILE_SKIP => Self::Lockfile,
            super::HASH_STAMPED_SKIP => Self::HashStamped,
            _ if starts(super::INVALID_UTF8_PREFIX) => Self::InvalidUtf8,
            _ if starts(DISABLED_SKIP_PREFIX) => Self::EnginesDisabled,
            _ if (starts(NO_LINT_RULES_SKIP_PREFIX) || starts(FILTERED_LINT_SKIP))
                && reason.ends_with(QUALITY_ONLY_SKIP_SUFFIX) =>
            {
                Self::QualityOnly
            }
            _ if starts(FILTERED_LINT_SKIP) => Self::Filtered,
            _ if starts(NO_LINT_RULES_SKIP_PREFIX) => Self::NoLintRules,
            _ if starts(TOO_LARGE_SKIP_PREFIX) => Self::FileTooLarge,
            _ if starts(ONLY_SELECTS_NOTHING_SKIP_PREFIX) => Self::Withdrawn,
            _ if starts(COMPONENT_MISSING_SKIP_PREFIX) || starts(COMPONENT_REASON_ESCAPE) => Self::ComponentMissing,
            _ => Self::Other,
        }
    }
}

/// Why a file failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// An engine could not process the file, or could not run at all.
    RunError,
}

/// Why a native tool did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DegradedKind {
    /// The binary was not found ([`MISSING_TOOL_REASON`]).
    MissingNativeTool,
}

/// [`SkippedFile`] as serialized: the entry plus its [`SkipKind`].
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schemars", schemars(rename = "SkippedFile"))]
pub(crate) struct SkippedFileView {
    path: PathBuf,
    reason: String,
    kind: SkipKind,
}

impl From<SkippedFile> for SkippedFileView {
    fn from(entry: SkippedFile) -> Self {
        let kind = SkipKind::of(&entry.reason);
        Self {
            path: entry.path,
            reason: entry.reason,
            kind,
        }
    }
}

/// [`LintError`] as serialized: the entry plus its [`ErrorKind`].
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schemars", schemars(rename = "LintError"))]
pub(crate) struct LintErrorView {
    path: PathBuf,
    message: String,
    kind: ErrorKind,
}

impl From<LintError> for LintErrorView {
    fn from(entry: LintError) -> Self {
        Self {
            path: entry.path,
            message: entry.message,
            kind: ErrorKind::RunError,
        }
    }
}

/// [`FormatError`] as serialized: the entry plus its [`ErrorKind`].
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schemars", schemars(rename = "FormatError"))]
pub(crate) struct FormatErrorView {
    path: PathBuf,
    message: String,
    kind: ErrorKind,
}

impl From<FormatError> for FormatErrorView {
    fn from(entry: FormatError) -> Self {
        Self {
            path: entry.path,
            message: entry.message,
            kind: ErrorKind::RunError,
        }
    }
}

/// [`DegradedTool`] as serialized: the entry plus its [`DegradedKind`].
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schemars", schemars(rename = "DegradedTool"))]
pub(crate) struct DegradedToolView {
    tool: String,
    #[serde(serialize_with = "language_id")]
    #[cfg_attr(feature = "schemars", schemars(with = "String"))]
    language: Language,
    reason: String,
    kind: DegradedKind,
    files: Vec<PathBuf>,
}

fn language_id<S: serde::Serializer>(language: &Language, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(language.id())
}

impl From<DegradedTool> for DegradedToolView {
    fn from(entry: DegradedTool) -> Self {
        debug_assert_eq!(entry.reason, MISSING_TOOL_REASON, "a degraded tool has one cause");
        Self {
            tool: entry.tool,
            language: entry.language,
            reason: entry.reason,
            kind: DegradedKind::MissingNativeTool,
            files: entry.files,
        }
    }
}

#[cfg(test)]
mod tests;
