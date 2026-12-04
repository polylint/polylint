//! The byte-level seam between the host and a loaded component.

use std::collections::HashSet;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use alef_component_runtime::{ComponentError, ComponentManager, LoadedComponent};
use poly_component_protocol::PolyComponent;
use poly_component_protocol::sidecar::{CONTRACT, METHOD_CALL, METHOD_DESCRIBE, pack_call};
use poly_config::run_control::RunControl;

use crate::components_gen::{POLY_ENTRY_SYMBOL, PolyProxy};

/// How often a sidecar call checks the run's [`RunControl`] while it waits for the child. The
/// tool wait loop polls at the same interval (ADR 0100).
const CONTROL_POLL: Duration = Duration::from_millis(25);

/// The two calls the component protocol needs; see [`poly_component_protocol`] for the framing.
///
/// `Send + Sync` because the host calls a component from its rayon worker pool.
pub trait ComponentTransport: Send + Sync {
    /// The component's encoded [`Describe`](poly_component_protocol::Describe).
    ///
    /// # Errors
    ///
    /// When the component cannot be reached.
    fn describe(&self) -> anyhow::Result<Vec<u8>>;

    /// One call: `header` is an encoded [`Request`](poly_component_protocol::Request), `body`
    /// carries file content. Returns an encoded [`Response`](poly_component_protocol::Response).
    ///
    /// # Errors
    ///
    /// When the call itself failed (not when the engine reported an error: that is a
    /// `Response`).
    fn call(&self, header: &[u8], body: &[u8]) -> anyhow::Result<Vec<u8>>;
}

/// Produces the [`ComponentTransport`] for a component the manager can install.
pub trait TransportConnector: Send + Sync {
    /// Install (download, verify, cache) `component_id` through `manager` and connect to it.
    ///
    /// # Errors
    ///
    /// When the component cannot be installed or connected.
    fn connect(&self, manager: &ComponentManager, component_id: &str) -> anyhow::Result<Arc<dyn ComponentTransport>>;
}

/// Connects through alef's runtime.
///
/// The component is downloaded, verified against the lock (size, SHA-256 and, for a signed lock,
/// its signature), cached and loaded with `ComponentManager::ensure_contract`. A dylib component is
/// then driven through the generated `PolyProxy` and the `PolyComponent` contract; the proxy comes
/// from `alef generate` (see `alef.toml`), so the contract hash it carries is the one the lock
/// records: a component built against a different contract fails to load rather than misbehave.
///
/// A component named in [`AlefConnector::with_sidecars`] is an executable: the manager spawns it
/// (see `ComponentManager::with_stdio_component`, which [`ComponentHost`](crate::ComponentHost)
/// sets for the same names) and the two protocol calls travel as `invoke_bytes` payloads, packed as
/// [`poly_component_protocol::sidecar`] describes. Engines cannot tell the two apart.
#[derive(Debug, Clone, Default)]
pub struct AlefConnector {
    sidecars: HashSet<String>,
}

impl AlefConnector {
    /// A connector that treats `ids` as sidecar executables and every other component as a dylib.
    #[must_use]
    pub fn with_sidecars(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            sidecars: ids.into_iter().collect(),
        }
    }
}

impl TransportConnector for AlefConnector {
    fn connect(&self, manager: &ComponentManager, component_id: &str) -> anyhow::Result<Arc<dyn ComponentTransport>> {
        let loaded = manager.ensure_contract(component_id, CONTRACT, POLY_ENTRY_SYMBOL)?;
        if self.sidecars.contains(component_id) {
            return Ok(Arc::new(SidecarTransport {
                loaded,
                worker: Mutex::new(None),
            }));
        }
        let proxy = PolyProxy::new(&loaded)?;
        Ok(Arc::new(ProxyTransport { proxy }))
    }
}

/// The byte-level seam over a sidecar executable: alef's framed stdio, one child. poly's sidecars
/// select stdio protocol 2, so alef pipelines concurrent calls over that child up to the
/// `max_in_flight` it declares.
///
/// A timeout, a crashed child or a malformed frame invalidates the connection inside alef (the
/// child is killed and reaped), so every later call fails with `sidecar_stopped`; this transport
/// never restarts it.
struct SidecarTransport {
    loaded: Arc<LoadedComponent>,
    /// The thread that drives the blocking call when the run can be stopped; see [`CallWorker`].
    worker: Mutex<Option<Arc<CallWorker>>>,
}

impl ComponentTransport for SidecarTransport {
    fn describe(&self) -> anyhow::Result<Vec<u8>> {
        Ok(self.loaded.invoke_bytes(METHOD_DESCRIBE, &[])?)
    }

    fn call(&self, header: &[u8], body: &[u8]) -> anyhow::Result<Vec<u8>> {
        let payload = pack_call(header, body)?;
        // alef's transport offers no per-call cancel, so the run's stop is observed by waiting on
        // a worker with a timeout instead of blocking here. A thread with no run context pinned
        // (the CLI) cannot be stopped and calls the child directly.
        let Some(control) = poly_config::run_context::pinned_control() else {
            return Ok(self.loaded.invoke_bytes(METHOD_CALL, &payload)?);
        };
        control.check().map_err(anyhow::Error::new)?;
        self.worker()?.call(payload, &control)
    }
}

impl SidecarTransport {
    /// The call worker, started on the first call a run can stop. One per transport, for the life
    /// of the connection: a per-call thread would spawn per file and copy the payload again.
    fn worker(&self) -> anyhow::Result<Arc<CallWorker>> {
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(worker) = worker.as_ref() {
            return Ok(Arc::clone(worker));
        }
        let started = Arc::new(CallWorker::start(Arc::clone(&self.loaded))?);
        *worker = Some(Arc::clone(&started));
        Ok(started)
    }
}

/// One long-lived thread that drives alef's blocking bytes call, so the calling thread can observe
/// the run's control while the child works.
///
/// The queue is bounded, so a burst of files pushes back on the callers instead of growing without
/// limit. A cancelled or past-deadline run stops waiting at once; the child is left to the
/// per-call sidecar timeout, which kills and reaps it (ADR 0100, ADR 0111). One worker serialises
/// the calls it drives, which is also what one child per component does.
struct CallWorker {
    jobs: SyncSender<Job>,
}

/// One call for the worker: the packed payload, moved rather than copied, and where to answer.
struct Job {
    payload: Vec<u8>,
    reply: SyncSender<Result<Vec<u8>, ComponentError>>,
}

impl CallWorker {
    fn start(loaded: Arc<LoadedComponent>) -> anyhow::Result<Self> {
        let (jobs, queue) = mpsc::sync_channel::<Job>(1);
        std::thread::Builder::new()
            .name("poly-sidecar-call".into())
            .spawn(move || {
                for job in queue {
                    let _ = job.reply.send(loaded.invoke_bytes(METHOD_CALL, &job.payload));
                }
            })?;
        Ok(Self { jobs })
    }

    fn call(&self, payload: Vec<u8>, control: &RunControl) -> anyhow::Result<Vec<u8>> {
        let (sender, replies) = mpsc::sync_channel(1);
        let mut job = Job { payload, reply: sender };
        // A stop observed while the queue is full dispatches nothing.
        loop {
            match self.jobs.try_send(job) {
                Ok(()) => break,
                Err(TrySendError::Full(unsent)) => {
                    job = unsent;
                    control.check().map_err(anyhow::Error::new)?;
                    std::thread::sleep(CONTROL_POLL);
                }
                Err(TrySendError::Disconnected(_)) => {
                    anyhow::bail!("the sidecar call thread ended without an answer");
                }
            }
        }
        loop {
            match replies.recv_timeout(CONTROL_POLL) {
                Ok(result) => return result.map_err(anyhow::Error::new),
                Err(RecvTimeoutError::Timeout) => control.check().map_err(anyhow::Error::new)?,
                Err(RecvTimeoutError::Disconnected) => {
                    anyhow::bail!("the sidecar call thread ended without an answer");
                }
            }
        }
    }
}

/// The byte-level seam over the generated contract proxy.
struct ProxyTransport {
    proxy: PolyProxy,
}

impl ComponentTransport for ProxyTransport {
    fn describe(&self) -> anyhow::Result<Vec<u8>> {
        Ok(self.proxy.describe()?)
    }

    fn call(&self, header: &[u8], body: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(self.proxy.call(header, body)?)
    }
}
