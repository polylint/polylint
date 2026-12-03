//! The byte-level seam between the host and a loaded component.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use alef_component_runtime::{ComponentManager, LoadedComponent};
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
    control: Option<RunControl>,
}

impl AlefConnector {
    /// A connector that treats `ids` as sidecar executables and every other component as a dylib.
    #[must_use]
    pub fn with_sidecars(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            sidecars: ids.into_iter().collect(),
            control: None,
        }
    }

    /// Bound an in-flight sidecar call by the run's control: when the run is cancelled or its
    /// deadline passes, the call returns [`Stopped`](poly_config::run_control::Stopped) instead of
    /// waiting for the child. The child is left to the per-call `sidecar_timeout`, which kills it
    /// and reaps it (ADR 0100, ADR 0111).
    #[must_use]
    pub fn with_control(mut self, control: Option<RunControl>) -> Self {
        self.control = control;
        self
    }
}

impl TransportConnector for AlefConnector {
    fn connect(&self, manager: &ComponentManager, component_id: &str) -> anyhow::Result<Arc<dyn ComponentTransport>> {
        let loaded = manager.ensure_contract(component_id, CONTRACT, POLY_ENTRY_SYMBOL)?;
        if self.sidecars.contains(component_id) {
            return Ok(Arc::new(SidecarTransport {
                loaded,
                control: self.control.clone(),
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
    control: Option<RunControl>,
}

impl ComponentTransport for SidecarTransport {
    fn describe(&self) -> anyhow::Result<Vec<u8>> {
        Ok(self.loaded.invoke_bytes(METHOD_DESCRIBE, &[])?)
    }

    fn call(&self, header: &[u8], body: &[u8]) -> anyhow::Result<Vec<u8>> {
        let payload = pack_call(header, body)?;
        match &self.control {
            Some(control) => with_control(&self.loaded, control, &payload),
            None => Ok(self.loaded.invoke_bytes(METHOD_CALL, &payload)?),
        }
    }
}

/// Invoke `METHOD_CALL` on `loaded`, abandoning the wait when `control` stops the run.
///
/// The call itself runs on a helper thread because alef's transport offers no per-call cancel:
/// `recv_timeout` is what turns the run's control into an answer. On a run **deadline** the helper
/// is joined, so the manager's timeout — capped at the time left in the run — has killed the child
/// before this returns. On **cancellation** it is left to that timeout (or the host's drop): the
/// call returns at once, which is what stops the runner, and the child is reaped when alef's own
/// deadline fires. This path is only taken for a host built with a control
/// (`HostOptions::control`), so the default run pays no thread.
fn with_control(loaded: &Arc<LoadedComponent>, control: &RunControl, payload: &[u8]) -> anyhow::Result<Vec<u8>> {
    if let Err(stopped) = control.check() {
        return Err(anyhow::Error::new(stopped));
    }
    let loaded = Arc::clone(loaded);
    let payload = payload.to_vec();
    let (sender, receiver) = channel();
    let mut helper = Some(
        std::thread::Builder::new()
            .name("poly-sidecar-call".into())
            .spawn(move || {
                let _ = sender.send(loaded.invoke_bytes(METHOD_CALL, &payload));
            })?,
    );
    loop {
        match receiver.recv_timeout(CONTROL_POLL) {
            Ok(result) => {
                if let Some(helper) = helper.take() {
                    let _ = helper.join();
                }
                return result.map_err(anyhow::Error::new);
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Err(stopped) = control.check() {
                    // A deadline is the end of the run, so wait for the timeout that kills the
                    // child; a cancellation returns now and lets the timeout reap it.
                    if stopped == poly_config::run_control::Stopped::DeadlineExceeded
                        && let Some(helper) = helper.take()
                    {
                        let _ = helper.join();
                    }
                    return Err(anyhow::Error::new(stopped));
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(helper) = helper.take() {
                    let _ = helper.join();
                }
                anyhow::bail!("the sidecar call thread ended without an answer")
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
