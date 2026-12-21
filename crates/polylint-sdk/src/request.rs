//! What a caller asks a [`Linter`](crate::Linter) to do.
//!
//! Both requests carry owned, typed inputs — `PathBuf`, not `&str`, and an explicit root rather
//! than an ambient working directory — so a long-lived handle can serve many repositories without
//! the caller converting back and forth, and the run's inputs outlive the call.

use std::path::PathBuf;

use poly_config::RunControl;
use poly_config::trust::TrustMode;

/// The inputs a lint and a format request share.
///
/// Private on purpose: the two public requests below are the API, and moving a field between them
/// is not a breaking change.
#[derive(Debug, Clone, Default)]
pub(crate) struct RunSpec {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) root: Option<PathBuf>,
    pub(crate) config: Option<PathBuf>,
    pub(crate) overrides: Vec<String>,
    pub(crate) trust: Option<TrustMode>,
    pub(crate) control: Option<RunControl>,
    pub(crate) exclude: Vec<String>,
    pub(crate) only: Vec<String>,
    pub(crate) skip: Vec<String>,
    pub(crate) no_cache: bool,
    pub(crate) jobs: Option<usize>,
}

impl RunSpec {
    fn new(paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        Self {
            paths: paths.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }
}

/// A lint run.
///
/// `LintRequest::new(["src", "tests"])` lints the named paths, relative to the linter's root or
/// failing with [`Error::Paths`](crate::Error::Paths); `paths` left empty means the whole root, as
/// `poly lint` with no arguments does. A path that resolves outside the root (absolute, `..` or a
/// symlink out of it) fails with [`Error::OutsideRoot`](crate::Error::OutsideRoot).
#[derive(Debug, Clone, Default)]
#[must_use = "a request does nothing until it is passed to Linter::lint"]
pub struct LintRequest {
    spec: RunSpec,
    fix: bool,
    debug: bool,
}

impl LintRequest {
    /// A request for `paths`.
    pub fn new(paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        Self {
            spec: RunSpec::new(paths),
            fix: false,
            debug: false,
        }
    }

    /// The directory the run is rooted at, standing in for the process working directory (ADR
    /// 0073): relative paths resolve against it, every working-directory read below the runner
    /// answers it, and reported paths are spelled relative to it.
    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.spec.root = Some(root.into());
        self
    }

    /// Use one explicit config file for every file, instead of discovering nested `poly.toml`
    /// files (ADR 0018). A relative path resolves against [`root`](Self::root) and must exist: a
    /// missing one fails the call with [`Error::Paths`](crate::Error::Paths), like a missing
    /// request path.
    pub fn config(mut self, config: impl Into<PathBuf>) -> Self {
        self.spec.config = Some(config.into());
        self
    }

    /// Override config keys as `poly lint --set KEY=VALUE` does, one entry per layer, a later entry
    /// winning.
    pub fn overrides(mut self, overrides: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.overrides = overrides.into_iter().map(Into::into).collect();
        self
    }

    /// How this request treats a repository's exec-capable config keys, in place of the mode the
    /// linter was built with.
    pub fn trust(mut self, trust: TrustMode) -> Self {
        self.spec.trust = Some(trust);
        self
    }

    /// A handle that can stop this run (and give it a deadline); see [`RunControl`].
    pub fn control(mut self, control: RunControl) -> Self {
        self.spec.control = Some(control);
        self
    }

    /// Extra gitignore-style exclude globs, merged with the config's `[discovery] exclude`.
    pub fn exclude(mut self, exclude: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.exclude = exclude.into_iter().map(Into::into).collect();
        self
    }

    /// Restrict the run to the engines with these names, as `--only` does. It never enables an
    /// engine the config left off; a name nothing answers to fails the call with
    /// [`Error::Engine`](crate::Error::Engine).
    ///
    /// Cannot be combined with [`skip`](Self::skip): the call fails with
    /// [`Error::InvalidRequest`](crate::Error::InvalidRequest), as the CLI refuses the two flags
    /// together.
    pub fn only(mut self, engines: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.only = engines.into_iter().map(Into::into).collect();
        self
    }

    /// Drop the engines with these names from the run, as `--skip` does.
    ///
    /// Cannot be combined with [`only`](Self::only); see there.
    pub fn skip(mut self, engines: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.skip = engines.into_iter().map(Into::into).collect();
        self
    }

    /// Bypass the content-hash result cache for this run.
    pub fn no_cache(mut self, no_cache: bool) -> Self {
        self.spec.no_cache = no_cache;
        self
    }

    /// Worker threads for this run; unset uses every logical core the linter's budget allows.
    pub fn jobs(mut self, jobs: usize) -> Self {
        self.spec.jobs = Some(jobs);
        self
    }

    /// Apply the available autofixes in place before reporting what remains, as `--fix` does.
    ///
    /// # The tree changes as the run goes
    ///
    /// A fix is written as soon as the file it belongs to is processed, not after the whole run
    /// succeeds. A call that then fails — [`Error::Component`](crate::Error::Component) for a
    /// component that turned out to be unusable, [`Error::Stopped`](crate::Error::Stopped) when a
    /// control stops the run, [`Error::Run`](crate::Error::Run) from a later phase — leaves those
    /// earlier rewrites in place, and the error does not say which files they touched. Run with
    /// `fix(false)` first when that matters.
    pub fn fix(mut self, fix: bool) -> Self {
        self.fix = fix;
        self
    }

    /// Collect per-engine debug data (cache hit/miss, timing) on the returned run.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    pub(crate) fn into_parts(self) -> (RunSpec, bool, bool) {
        (self.spec, self.fix, self.debug)
    }
}

/// A format run.
///
/// The dry run is the default: nothing is written unless [`write`](Self::write) is set.
#[derive(Debug, Clone, Default)]
#[must_use = "a request does nothing until it is passed to Linter::format"]
pub struct FormatRequest {
    spec: RunSpec,
    write: bool,
    debug: bool,
}

impl FormatRequest {
    /// A request for `paths`; a dry run unless [`write`](Self::write) is set.
    pub fn new(paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        Self {
            spec: RunSpec::new(paths),
            write: false,
            debug: false,
        }
    }

    /// The directory the run is rooted at; see [`LintRequest::root`].
    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.spec.root = Some(root.into());
        self
    }

    /// One explicit config file for every file; see [`LintRequest::config`].
    pub fn config(mut self, config: impl Into<PathBuf>) -> Self {
        self.spec.config = Some(config.into());
        self
    }

    /// `--set`-style overrides; see [`LintRequest::overrides`].
    pub fn overrides(mut self, overrides: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.overrides = overrides.into_iter().map(Into::into).collect();
        self
    }

    /// This request's trust mode; see [`LintRequest::trust`].
    pub fn trust(mut self, trust: TrustMode) -> Self {
        self.spec.trust = Some(trust);
        self
    }

    /// A handle that can stop this run; see [`LintRequest::control`].
    pub fn control(mut self, control: RunControl) -> Self {
        self.spec.control = Some(control);
        self
    }

    /// Extra exclude globs; see [`LintRequest::exclude`].
    pub fn exclude(mut self, exclude: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.exclude = exclude.into_iter().map(Into::into).collect();
        self
    }

    /// Restrict the run to these engines; see [`LintRequest::only`].
    pub fn only(mut self, engines: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.only = engines.into_iter().map(Into::into).collect();
        self
    }

    /// Drop these engines from the run; see [`LintRequest::skip`].
    pub fn skip(mut self, engines: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.spec.skip = engines.into_iter().map(Into::into).collect();
        self
    }

    /// Bypass the content-hash result cache for this run.
    pub fn no_cache(mut self, no_cache: bool) -> Self {
        self.spec.no_cache = no_cache;
        self
    }

    /// Worker threads for this run; see [`LintRequest::jobs`].
    pub fn jobs(mut self, jobs: usize) -> Self {
        self.spec.jobs = Some(jobs);
        self
    }

    /// Rewrite changed files in place instead of reporting that they would change.
    ///
    /// # The tree changes as the run goes
    ///
    /// A file is rewritten as soon as it is processed, not after the whole run succeeds.
    /// A call that then fails — [`Error::Component`](crate::Error::Component) for a component that
    /// turned out to be unusable, [`Error::Stopped`](crate::Error::Stopped) when a control stops
    /// the run, [`Error::Run`](crate::Error::Run) from a later phase — leaves those earlier
    /// rewrites in place, and the error does not say which files they touched. A dry run (the
    /// default) is the way to see what would change first.
    pub fn write(mut self, write: bool) -> Self {
        self.write = write;
        self
    }

    /// Collect per-engine debug data on the returned run.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    pub(crate) fn into_parts(self) -> (RunSpec, bool, bool) {
        (self.spec, self.write, self.debug)
    }
}
