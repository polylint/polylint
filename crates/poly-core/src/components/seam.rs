//! Per-run component inputs: the host and index a run uses, and the dev lock variable.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use poly_component_host::ComponentHost;
use poly_component_index::ComponentIndex;
use poly_config::RunContextBuilder;

use crate::runner::RunOptions;

/// Names a component lock file that stands in for the embedded one, so a development build can
/// install from a `file://` lock. Compiled only under the `dev-lock` feature: a build without it
/// never reads the variable, and the name is absent from the binary (the release workflow
/// greps for it).
#[cfg(feature = "dev-lock")]
pub const LOCK_ENV: &str = "POLY_COMPONENT_DEV_LOCK";

/// The component host and the component index one run uses, carried in the run's
/// [`RunContext`](poly_config::RunContext) (ADR 0106).
///
/// Set either with [`RunContextComponentsExt`] on the context builder and pass the same
/// [`Arc<RunContext>`] as [`RunOptions::context`](crate::RunOptions::context):
///
/// ```
/// # use std::sync::Arc;
/// # use poly_core::components::RunContextComponentsExt;
/// # use poly_config::trust::TrustMode;
/// # fn build(host: Arc<poly_component_host::ComponentHost>) -> poly_config::RunContext {
/// poly_config::RunContext::builder(TrustMode::Enforce)
///     .component_host(host)
///     .build()
/// # }
/// ```
///
/// The two are independent: a caller may pass a host, an index, both, or neither.
///
/// # The lock
///
/// A run with no host builds one from a component lock. A build embeds one at compile time
/// (`POLY_COMPONENT_LOCK_FILE`), which a program that depends on the crate as a source dependency
/// has no way to set. [`with_lock_file`](Self::with_lock_file) names a `poly-components.lock.json`
/// at runtime instead, and the run builds its host from that file in place of the embedded lock. The
/// file must come from a release of the same version as the build: a component records the
/// contract it was built against, and one whose contract differs from this build's is reported as
/// incompatible before anything is downloaded. A host passed with
/// [`with_host`](Self::with_host) wins over a lock file.
///
/// # The host is used as given
///
/// A host passed here is the one the run loads through; the run never builds a host of its own
/// in its place and never calls [`ComponentHost::seal`] on it. The caller therefore owns the
/// host's lock, cache root, offline flag, connector and load gating. The run still applies its
/// own `[components] install` / `on_missing` policy and its `--only` / `--skip` selection on top,
/// because those decide what the run asks the host for, not how the host answers.
///
/// A host shared by several runs keeps its components loaded across them: the library, its
/// initialised connection and the configs registered on it are not downloaded or loaded again,
/// and each run is announced to the component before its first request, so a component's
/// per-run memos do not leak into the next run. Two runs handed two hosts share nothing.
///
/// With no host, the run builds one from the embedded lock exactly as it does with no context at
/// all — the CLI's path.
///
/// # The index is separate
///
/// A run with an index and no host resolves the components it needs from the given index and then
/// builds a host from the embedded lock; a run with a host and no index resolves them from the
/// compiled-in index. Either way the index names what the run needs, and the host only serves it.
#[derive(Clone, Default)]
pub struct ComponentServices {
    host: Option<Arc<ComponentHost>>,
    index: Option<Arc<ComponentIndex>>,
    lock_file: Option<PathBuf>,
}

impl ComponentServices {
    /// No part set: a run with these services behaves as one with no services at all.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether no part is set, which a caller treats as no services at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.host.is_none() && self.index.is_none() && self.lock_file.is_none()
    }

    /// Use `host` as the run's component host.
    #[must_use]
    pub fn with_host(mut self, host: Arc<ComponentHost>) -> Self {
        self.host = Some(host);
        self
    }

    /// Resolve the run's components against `index` instead of the compiled-in one.
    #[must_use]
    pub fn with_index(mut self, index: Arc<ComponentIndex>) -> Self {
        self.index = Some(index);
        self
    }

    /// Build the run's component host from the component lock at `path` instead of the embedded one.
    ///
    /// The file is read when a run first needs a component, so a path that cannot be read makes
    /// every component of that run incompatible, with the read error as the reason, rather than
    /// failing here. An explicit [`with_host`](Self::with_host) takes precedence.
    #[must_use]
    pub fn with_lock_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.lock_file = Some(path.into());
        self
    }

    /// The host to load through, or `None` to build one from the embedded lock.
    #[must_use]
    pub fn host(&self) -> Option<&Arc<ComponentHost>> {
        self.host.as_ref()
    }

    /// The component lock file a host is built from, or `None` for the embedded lock.
    #[must_use]
    pub fn lock_file(&self) -> Option<&Path> {
        self.lock_file.as_deref()
    }

    /// The index to resolve components against, or `None` for the compiled-in one.
    #[must_use]
    pub fn index(&self) -> Option<&Arc<ComponentIndex>> {
        self.index.as_ref()
    }

    /// The services `opts` asks for: the extension on its
    /// [`context`](RunOptions::context), if it carries one.
    ///
    /// Read from the options rather than the context pinned on the calling thread, so a run asked
    /// a question before it starts ([`crate::needs_components`]) answers what it will run with.
    #[must_use]
    pub fn of_run(opts: &RunOptions) -> Option<&Self> {
        opts.context.as_deref()?.extension::<Self>()
    }
}

impl std::fmt::Debug for ComponentServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComponentServices")
            .field("host", &self.host.is_some())
            .field("index", &self.index.is_some())
            .field("lock_file", &self.lock_file)
            .finish()
    }
}

/// Builder methods that give a run its component host and index on a [`RunContextBuilder`].
pub trait RunContextComponentsExt: Sized {
    /// Load the run's components through `host`, as given; see [`ComponentServices`].
    #[must_use]
    fn component_host(self, host: Arc<ComponentHost>) -> Self;

    /// Resolve the run's components against `index`; see [`ComponentServices`].
    #[must_use]
    fn component_index(self, index: Arc<ComponentIndex>) -> Self;
}

impl RunContextComponentsExt for RunContextBuilder {
    fn component_host(self, host: Arc<ComponentHost>) -> Self {
        self.extension_with::<ComponentServices>(|services| services.host = Some(host))
    }

    fn component_index(self, index: Arc<ComponentIndex>) -> Self {
        self.extension_with::<ComponentServices>(|services| services.index = Some(index))
    }
}

/// The component index a run resolves engines against: the one its context carries, else the
/// compiled-in index. The pre-plan pass and `--only` / `--skip` validation both read it, so a name
/// the validation accepts is one the pre-plan pass can serve.
pub(crate) fn run_index(opts: &RunOptions) -> &ComponentIndex {
    match ComponentServices::of_run(opts).and_then(ComponentServices::index) {
        Some(index) => index,
        None => poly_component_index::index(),
    }
}

/// The host a run loads through when its context passes one; `None` leaves the run to build a
/// host from the embedded lock.
pub(crate) fn run_host(opts: &RunOptions) -> Option<&Arc<ComponentHost>> {
    ComponentServices::of_run(opts).and_then(ComponentServices::host)
}

/// The component lock file a run's context names, if any.
pub(crate) fn run_lock_file(opts: &RunOptions) -> Option<&Path> {
    ComponentServices::of_run(opts).and_then(ComponentServices::lock_file)
}
