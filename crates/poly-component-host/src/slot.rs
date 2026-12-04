//! One component's lazily established connection: load once, remember failure, register configs.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use alef_component_runtime::ComponentManager;
use anyhow::Context;
use poly_component_protocol::{
    ConfigId, Describe, PROTOCOL_VERSION, Payload, Request, Response, WireBatchSupport, WireError, WireErrorKind,
    WireLog, WireLogLevel, decode_describe, decode_response, encode_request,
};
use poly_engine_api::component_wire::engine_config_to_wire;
use poly_engine_api::config::EngineConfig;
use poly_engine_api::host_hooks::run_epoch;

use crate::transport::ComponentTransport;

/// Settings sent to the component with [`Request::Init`].
#[derive(Debug, Clone)]
pub struct InitParams {
    /// Host (poly) version.
    pub host_version: String,
    /// Worker threads the component may use.
    pub threads: u32,
    /// Stack size in bytes of the host's worker threads.
    pub stack_size: u64,
    /// Most verbose level the host wants in responses.
    pub max_log_level: WireLogLevel,
}

impl Default for InitParams {
    fn default() -> Self {
        Self {
            host_version: env!("CARGO_PKG_VERSION").to_owned(),
            threads: std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX)),
            stack_size: 16 * 1024 * 1024,
            max_log_level: WireLogLevel::Debug,
        }
    }
}

/// Where a [`ComponentSlot`] stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotStatus {
    /// Not loaded yet; nothing has needed the component.
    Unloaded,
    /// Loaded, initialised and verified against its index entry.
    Ready,
    /// Loading failed; the message is what every later use reports.
    Failed(String),
}

/// How many times a failed load is retried, and how long to wait between attempts.
///
/// The default, [`RetryPolicy::NONE`], attempts a load once and remembers the failure, which is
/// what a run wants: a component that cannot load is a condition a retry does not change, and
/// every later use reports the same message instead of paying the load again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Extra load attempts after the first. Zero, the default, retries nothing, so at most
    /// `retries + 1` attempts are made for one connection.
    pub retries: u32,
    /// How long to wait between two attempts; zero retries immediately.
    pub delay: Duration,
}

impl RetryPolicy {
    /// One attempt, a failure remembered.
    pub const NONE: Self = Self {
        retries: 0,
        delay: Duration::ZERO,
    };
}

enum State {
    Unloaded,
    Ready(Arc<Connection>),
    Failed(Arc<str>),
}

type Loader = Box<dyn Fn() -> anyhow::Result<Arc<dyn ComponentTransport>> + Send + Sync>;

/// A component that is loaded on first use. Cloned engines of one component share one slot.
pub struct ComponentSlot {
    component_id: String,
    expected: Option<Describe>,
    init: InitParams,
    retry: RetryPolicy,
    /// The manager this component's sidecar respawns under, when a respawn is possible; see
    /// [`Session`].
    respawns: Option<Arc<ComponentManager>>,
    loader: Loader,
    state: Mutex<State>,
}

impl std::fmt::Debug for ComponentSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComponentSlot")
            .field("component_id", &self.component_id)
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl ComponentSlot {
    /// A slot that runs `loader` on first use. When `expected` is set, the component's
    /// `describe()` must agree with it on the protocol and the engines (the index the host answered
    /// static questions from); the component version is not compared. `retry` bounds how often a
    /// failed load is attempted. `respawns` names the manager a sidecar of this component is
    /// restarted under, when it can be; see the per-connection session replay in this module.
    pub fn lazy(
        component_id: impl Into<String>,
        expected: Option<Describe>,
        init: InitParams,
        retry: RetryPolicy,
        respawns: Option<Arc<ComponentManager>>,
        loader: impl Fn() -> anyhow::Result<Arc<dyn ComponentTransport>> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            component_id: component_id.into(),
            expected,
            init,
            retry,
            respawns,
            loader: Box::new(loader),
            state: Mutex::new(State::Unloaded),
        })
    }

    /// A slot over an already available transport; it is still initialised lazily.
    pub fn from_transport(
        component_id: impl Into<String>,
        expected: Option<Describe>,
        init: InitParams,
        transport: Arc<dyn ComponentTransport>,
    ) -> Arc<Self> {
        Self::lazy(component_id, expected, init, RetryPolicy::NONE, None, move || {
            Ok(Arc::clone(&transport))
        })
    }

    /// A slot that has already failed with `reason`; every use reports it.
    pub fn failed(component_id: impl Into<String>, reason: impl Into<String>) -> Arc<Self> {
        let reason: Arc<str> = Arc::from(reason.into());
        Arc::new(Self {
            component_id: component_id.into(),
            expected: None,
            init: InitParams::default(),
            retry: RetryPolicy::NONE,
            respawns: None,
            loader: Box::new(|| anyhow::bail!("component is unavailable")),
            state: Mutex::new(State::Failed(reason)),
        })
    }

    /// The component's id.
    #[must_use]
    pub fn component_id(&self) -> &str {
        &self.component_id
    }

    /// Where the slot stands, without loading anything.
    #[must_use]
    pub fn status(&self) -> SlotStatus {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            State::Unloaded => SlotStatus::Unloaded,
            State::Ready(_) => SlotStatus::Ready,
            State::Failed(reason) => SlotStatus::Failed(reason.to_string()),
        }
    }

    /// The live connection, loading the component on the first call.
    ///
    /// Concurrent first calls serialise on the load, so it happens once. A failed load is
    /// remembered: later calls return the same message without retrying, unless the slot was
    /// built with a [`RetryPolicy`], which bounds how many attempts one call makes. A panic while
    /// loading is a failure like any other and is retried no further than that bound.
    ///
    /// A connection is never forgotten: after [`ComponentSlot::reset`] a failed slot loads again,
    /// but a ready one keeps its connection.
    ///
    /// # Errors
    ///
    /// When the component cannot be loaded, initialised or verified against its index entry.
    pub fn connection(&self) -> anyhow::Result<Arc<Connection>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            State::Ready(connection) => return Ok(Arc::clone(connection)),
            State::Failed(reason) => anyhow::bail!("{reason}"),
            State::Unloaded => {}
        }
        // A stopped run starts no load, and the slot stays unloaded rather than remembering a
        // failure that says nothing about the component: a later run on the same host must be able
        // to load it (ADR 0106, ADR 0111).
        poly_config::run_context::check_stopped().map_err(anyhow::Error::new)?;
        // The load, every attempt and the delay between them happen under the state lock, so a
        // second caller waits for this one's answer instead of starting a load of its own.
        let mut retried = 0;
        let loaded = loop {
            match self.try_load() {
                Ok(connection) => break Ok(connection),
                Err(_) if retried < self.retry.retries => {
                    retried += 1;
                    if !self.retry.delay.is_zero() {
                        std::thread::sleep(self.retry.delay);
                    }
                }
                Err(error) => break Err(error),
            }
        };
        match loaded {
            Ok(connection) => {
                let connection = Arc::new(connection);
                *state = State::Ready(Arc::clone(&connection));
                Ok(connection)
            }
            Err(error) => {
                let reason: Arc<str> = Arc::from(format!("{error:#}"));
                *state = State::Failed(Arc::clone(&reason));
                anyhow::bail!("{reason}")
            }
        }
    }

    /// One load attempt; a panic is turned into the failure it is, never propagated to a caller.
    fn try_load(&self) -> anyhow::Result<Connection> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.load())).unwrap_or_else(|payload| {
            Err(anyhow::anyhow!(
                "loading component `{}` panicked: {}",
                self.component_id,
                poly_engine_api::engine_guard::panic_message(payload.as_ref())
            ))
        })
    }

    /// Return a failed slot to unloaded, so the next use loads the component again.
    ///
    /// A ready slot is left alone: its connection is live and dropping it would not unload the
    /// component, only make the next call load a second copy. An unloaded slot is already reset.
    /// Returns whether this call reset anything.
    pub fn reset(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(&*state, State::Failed(_)) {
            *state = State::Unloaded;
            return true;
        }
        false
    }

    fn load(&self) -> anyhow::Result<Connection> {
        let id = &self.component_id;
        let transport = (self.loader)().with_context(|| format!("failed to load component `{id}`"))?;
        let session = self.respawns.as_ref().map(|manager| Session {
            manager: Arc::clone(manager),
            component_id: id.clone(),
            state: Mutex::new(SessionState {
                generation: manager.sidecar_restart_count(id).unwrap_or(0),
                ..SessionState::default()
            }),
        });
        let connection = Connection::with_session(transport, session);
        let answer = connection
            .send_plain(&Request::Init {
                protocol: PROTOCOL_VERSION,
                host_version: self.init.host_version.clone(),
                threads: self.init.threads,
                stack_size: self.init.stack_size,
                max_log_level: self.init.max_log_level,
            })
            .with_context(|| format!("component `{id}` rejected Init"))?;
        let Payload::Init { protocol, .. } = answer else {
            anyhow::bail!("component `{id}` answered Init with an unexpected payload");
        };
        anyhow::ensure!(
            protocol == PROTOCOL_VERSION,
            "component `{id}` speaks protocol {protocol}, this poly speaks {PROTOCOL_VERSION}"
        );
        let describe = decode_describe(
            &connection
                .transport
                .describe()
                .with_context(|| format!("describe `{id}`"))?,
        )
        .with_context(|| format!("component `{id}` returned a malformed description"))?;
        if let Some(expected) = &self.expected {
            // The index records no component version, so only the protocol and the engines are
            // compared.
            anyhow::ensure!(
                describe.protocol == expected.protocol && describe.engines == expected.engines,
                "component `{id}` describes itself differently from the index it was resolved with"
            );
        }
        Ok(connection)
    }
}

/// The session this connection built on its sidecar child, and the way it notices the child was
/// replaced.
///
/// alef respawns a crashed child from the verified executable, but the new process has none of the
/// [`Init`](Request::Init) and [`RegisterConfig`](Request::RegisterConfig) calls the old one had.
/// Only the connection can replay them: alef's `SidecarSessionSetup` is manager-wide and receives
/// no component id, so one setup for a host would replay a component's `Init` into every other
/// component's child (`Init was already called`). A per-connection session is also bounded by the
/// connection's own registrations. Armed only for a sidecar whose host allows respawns.
struct Session {
    manager: Arc<ComponentManager>,
    component_id: String,
    state: Mutex<SessionState>,
}

#[derive(Default)]
struct SessionState {
    /// The child generation the recorded headers were sent to, guarded by the replay itself so a
    /// second worker that saw the same respawn finds the work done.
    generation: u32,
    init: Option<Vec<u8>>,
    configs: BTreeMap<ConfigId, Vec<u8>>,
}

impl Session {
    /// How many times alef has respawned this component's child: a new value means the child this
    /// connection talks to may not be the one it built its session on.
    fn generation(&self) -> u32 {
        self.manager.sidecar_restart_count(&self.component_id).unwrap_or(0)
    }
}

/// An initialised connection: the transport plus the configs registered on it.
pub struct Connection {
    transport: Arc<dyn ComponentTransport>,
    session: Option<Session>,
    configs: RwLock<Configs>,
    /// `BatchSupport` answers per engine and config fingerprint (see [`Connection::batch_support`]).
    batch_support: RwLock<HashMap<(&'static str, [u8; 32]), WireBatchSupport>>,
    /// The host run ([`run_epoch`]) the component last heard of (see [`Connection::enter_run`]).
    announced_run: AtomicU64,
    /// Serialises the announcement, so no request of a run overtakes it.
    announcing: Mutex<()>,
    /// Ids handed to this child. The protocol treats an id as opaque, so a per-connection space is
    /// enough: no two connections of one host share a child.
    next_config_id: AtomicU32,
}

struct Configs {
    ids: HashMap<[u8; 32], ConfigId>,
}

enum CallFailure {
    Wire(WireError),
    Transport(anyhow::Error),
}

impl Connection {
    fn with_session(transport: Arc<dyn ComponentTransport>, session: Option<Session>) -> Self {
        Self {
            transport,
            session,
            configs: RwLock::new(Configs { ids: HashMap::new() }),
            batch_support: RwLock::new(HashMap::new()),
            // A component loaded in this run has memoised nothing from an earlier one.
            announced_run: AtomicU64::new(run_epoch()),
            announcing: Mutex::new(()),
            next_config_id: AtomicU32::new(1),
        }
    }

    /// Whether the run this connection serves should stop.
    ///
    /// The answer comes from the [`RunContext`](poly_config::RunContext) pinned on the calling
    /// thread, never from the host: a host may serve many runs (ADR 0106), and a cancellation
    /// kept on the host would fail every later run on it.
    fn check_stopped(&self) -> anyhow::Result<()> {
        poly_config::run_context::check_stopped().map_err(anyhow::Error::new)
    }

    /// Announce the host's current run to the component, once, before the run's first request.
    ///
    /// A component memoises what it reads from project files (`.oxlintrc.json`, …) for the
    /// length of a run, in statics of its own that the host cannot clear. A long-lived host
    /// (`poly mcp`) starts many runs over one loaded component, and without the announcement the
    /// second run would lint with the first one's configs and cache the result under the new
    /// config's key. Costs one atomic load per request once announced, and nothing at all in a
    /// one-run process.
    ///
    /// A component that does not know the request is left alone: it has no run memos this host
    /// could reach, and that is no reason to fail the run.
    fn enter_run(&self) -> anyhow::Result<()> {
        // A stopped run starts no further component call; one already in flight is bounded by the
        // sidecar timeout (ADR 0100), or abandoned by the sidecar transport's control check.
        self.check_stopped()?;
        let current = run_epoch();
        if self.announced_run.load(Ordering::Acquire) == current {
            return Ok(());
        }
        let _serial = self.announcing.lock().unwrap_or_else(PoisonError::into_inner);
        if self.announced_run.load(Ordering::Acquire) == current {
            return Ok(());
        }
        match self.send(&Request::RunBoundary { run: current }, &[]) {
            Ok(_) => {}
            Err(CallFailure::Wire(error))
                if matches!(error.kind, WireErrorKind::Protocol | WireErrorKind::Unsupported) =>
            {
                tracing::debug!("component does not take RunBoundary: {}", error.message);
            }
            Err(CallFailure::Wire(error)) => return Err(wire_error_to_anyhow("component", error)),
            Err(CallFailure::Transport(error)) => return Err(error),
        }
        self.announced_run.store(current, Ordering::Release);
        Ok(())
    }

    fn send(&self, request: &Request, body: &[u8]) -> Result<Payload, CallFailure> {
        // A stop observed between calls must not dispatch another request (registration, the
        // engine call, the retry or the run announcement); one already in flight is bounded by the
        // sidecar timeout or abandoned by the transport. The check runs before dispatch.
        self.check_stopped().map_err(CallFailure::Transport)?;
        let header = encode_request(request).map_err(|error| CallFailure::Transport(error.into()))?;
        let name = request.variant_name();
        // `Init` is the first call of a session, so a child alef replaces while it is in flight is
        // exactly the child it was meant for; every other request needs the replayed session first.
        let opens_session = matches!(request, Request::Init { .. });
        let mut replayed = false;
        loop {
            self.replay_session().map_err(CallFailure::Transport)?;
            let generation = self.generation();
            let answer = self.exchange(&header, body, name);
            let respawned = self.generation() != generation && !replayed && !opens_session;
            if !respawned {
                if answer.is_ok() {
                    self.remember(request, &header);
                }
                return answer;
            }
            // The child was replaced while this request was in flight, so the answer is a child's
            // that had not been given this connection's session. Replay it and ask once more.
            replayed = true;
        }
    }

    /// One request on the transport, with no session bookkeeping: the callers decide what a
    /// respawned child or a failed call means.
    fn exchange(&self, header: &[u8], body: &[u8], name: &str) -> Result<Payload, CallFailure> {
        let bytes = self
            .transport
            .call(header, body)
            .map_err(|error| CallFailure::Transport(error.context(format!("component call {name} failed"))))?;
        let response: Response = decode_response(&bytes).map_err(|error| {
            CallFailure::Transport(
                anyhow::Error::new(error).context(format!("component answered {name} with a malformed response")),
            )
        })?;
        emit_logs(&response.logs);
        response.result.map_err(CallFailure::Wire)
    }

    /// The child generation this connection's session was last brought up to date with. Always
    /// `0` when no session is armed, so nothing looks respawned.
    fn generation(&self) -> u32 {
        self.session.as_ref().map_or(0, Session::generation)
    }

    /// Replay this connection's own `Init` and configs on the child alef started in place of the
    /// one they were built on, once per generation.
    ///
    /// A failed replay stops the call that triggered it: the child cannot serve this connection.
    fn replay_session(&self) -> anyhow::Result<()> {
        let Some(session) = &self.session else {
            return Ok(());
        };
        // The lock is held across the calls on purpose: a second worker that saw the same respawn
        // waits here and then finds the session already replayed.
        let mut state = session.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current = session.generation();
        if state.generation == current {
            return Ok(());
        }
        if let Some(init) = state.init.as_deref() {
            let answer = self.exchange(init, &[], "Init").map_err(failure_to_anyhow)?;
            anyhow::ensure!(
                matches!(answer, Payload::Init { .. }),
                "component answered a replayed Init with an unexpected payload"
            );
        }
        for header in state.configs.values() {
            let answer = self
                .exchange(header, &[], "RegisterConfig")
                .map_err(failure_to_anyhow)?;
            anyhow::ensure!(
                matches!(answer, Payload::Ok),
                "component answered a replayed RegisterConfig with an unexpected payload"
            );
        }
        state.generation = current;
        Ok(())
    }

    /// Keep the two requests a respawned child must receive again: `Init`, which also pins the
    /// generation it was built on, and every accepted `RegisterConfig`. Other requests build on
    /// them, so they are not recorded — and an ordinary call takes no lock here.
    fn remember(&self, request: &Request, header: &[u8]) {
        let Some(session) = &self.session else { return };
        match request {
            Request::Init { .. } => {
                let mut state = session.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.init = Some(header.to_vec());
                state.generation = session.generation();
            }
            Request::RegisterConfig { id, .. } => {
                session
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .configs
                    .insert(*id, header.to_vec());
            }
            _ => {}
        }
    }

    fn send_plain(&self, request: &Request) -> anyhow::Result<Payload> {
        self.send(request, &[]).map_err(|failure| match failure {
            CallFailure::Wire(error) => wire_error_to_anyhow("component", error),
            CallFailure::Transport(error) => error,
        })
    }

    fn config_id(&self, fingerprint: [u8; 32], cfg: &EngineConfig) -> anyhow::Result<ConfigId> {
        if let Some(id) = self
            .configs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .ids
            .get(&fingerprint)
        {
            return Ok(*id);
        }
        let mut configs = self.configs.write().unwrap_or_else(PoisonError::into_inner);
        // Another worker may have registered it while this one waited for the write lock.
        if let Some(id) = configs.ids.get(&fingerprint) {
            return Ok(*id);
        }
        let id = self.next_config_id.fetch_add(1, Ordering::Relaxed);
        let request = Request::RegisterConfig {
            id,
            config: engine_config_to_wire(cfg),
        };
        match self.send(&request, &[]) {
            Ok(Payload::Ok) => {}
            Ok(_) => anyhow::bail!("component answered RegisterConfig with an unexpected payload"),
            Err(CallFailure::Wire(error)) => return Err(wire_error_to_anyhow("component", error)),
            Err(CallFailure::Transport(error)) => return Err(error),
        }
        configs.ids.insert(fingerprint, id);
        Ok(id)
    }

    fn forget_config(&self, fingerprint: [u8; 32], id: ConfigId) {
        let mut configs = self.configs.write().unwrap_or_else(PoisonError::into_inner);
        if configs.ids.get(&fingerprint) == Some(&id) {
            configs.ids.remove(&fingerprint);
            // The child rejected the id, so a replay must not send it again.
            if let Some(session) = &self.session {
                session
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .configs
                    .remove(&id);
            }
        }
    }

    /// A request that names a registered config.
    ///
    /// `cfg` is registered on first use (once per [`EngineConfig::fingerprint`]) and its id is
    /// written into `request` ([`Request::config_mut`]; whatever id the caller put there is
    /// replaced). If the component reports the id as unknown, the config is registered again and
    /// the request retried once with the new id. The request is built once and re-pointed rather than
    /// rebuilt per attempt, so its file descriptors are never cloned.
    ///
    /// # Errors
    ///
    /// The component's error with `engine`'s panic wording, or the transport failure.
    pub fn call(&self, engine: &str, cfg: &EngineConfig, mut request: Request, body: &[u8]) -> anyhow::Result<Payload> {
        anyhow::ensure!(
            request.config_mut().is_some(),
            "{} names no registered config",
            request.variant_name()
        );
        self.enter_run()?;
        let fingerprint = cfg.fingerprint();
        let mut retried = false;
        loop {
            let id = self.config_id(fingerprint, cfg)?;
            if let Some(slot) = request.config_mut() {
                *slot = id;
            }
            match self.send(&request, body) {
                Ok(payload) => return Ok(payload),
                Err(CallFailure::Wire(error)) if error.kind == WireErrorKind::UnknownConfig && !retried => {
                    retried = true;
                    self.forget_config(fingerprint, id);
                }
                Err(CallFailure::Wire(error)) => return Err(wire_error_to_anyhow(engine, error)),
                Err(CallFailure::Transport(error)) => return Err(error),
            }
        }
    }

    /// `Batching::batch_support` of `engine` under `cfg`, asked once per engine and config for the life
    /// of the connection.
    ///
    /// The answer depends on the config alone, and the runner asks it for every file it considers
    /// batching; asking the component each time cost a round trip per file. A failure is not
    /// remembered: it is not an answer about the config.
    ///
    /// # Errors
    ///
    /// The component's error, an unexpected payload, or the transport failure.
    pub fn batch_support(&self, engine: &'static str, cfg: &EngineConfig) -> anyhow::Result<WireBatchSupport> {
        let key = (engine, cfg.fingerprint());
        if let Some(known) = self
            .batch_support
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(*known);
        }
        let request = Request::BatchSupport {
            engine: engine.to_owned(),
            config: 0,
        };
        let Payload::BatchSupport(support) = self.call(engine, cfg, request, &[])? else {
            anyhow::bail!("component answered BatchSupport for '{engine}' with an unexpected payload");
        };
        // Two workers that both missed asked the same question and got the same answer.
        self.batch_support
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, support);
        Ok(support)
    }

    /// A request that names no config (`LintCacheSalt`).
    ///
    /// # Errors
    ///
    /// The component's error with `engine`'s panic wording, or the transport failure.
    pub fn call_plain(&self, engine: &str, request: &Request, body: &[u8]) -> anyhow::Result<Payload> {
        self.enter_run()?;
        self.send(request, body).map_err(|failure| match failure {
            CallFailure::Wire(error) => wire_error_to_anyhow(engine, error),
            CallFailure::Transport(error) => error,
        })
    }
}

/// Map a failed call to an `anyhow` error, for the paths that have no caller to hand a
/// [`CallFailure`] to.
fn failure_to_anyhow(failure: CallFailure) -> anyhow::Error {
    match failure {
        CallFailure::Wire(error) => wire_error_to_anyhow("component", error),
        CallFailure::Transport(error) => error,
    }
}

/// Map a component's error to an `anyhow` error.
///
/// A panic reads exactly like the in-process engine guard's error; any other error keeps its
/// message on top and its causes as the context chain.
#[must_use]
pub fn wire_error_to_anyhow(engine: &str, error: WireError) -> anyhow::Error {
    match error.kind {
        // The producer already words a panic like the engine guard (naming the engine that panicked).
        WireErrorKind::Panic => anyhow::anyhow!("{}", error.message),
        WireErrorKind::Error => {
            let mut causes = error.chain.iter().rev();
            let Some(root) = causes.next() else {
                return anyhow::anyhow!("{}", error.message);
            };
            let mut out = anyhow::anyhow!("{root}");
            for cause in causes {
                out = out.context(cause.clone());
            }
            out.context(error.message)
        }
        WireErrorKind::UnknownConfig => anyhow::anyhow!("component lost a registered config: {}", error.message),
        WireErrorKind::UnknownEngine => anyhow::anyhow!("component does not host engine '{engine}': {}", error.message),
        WireErrorKind::Protocol => anyhow::anyhow!("component protocol error: {}", error.message),
        WireErrorKind::Unsupported => anyhow::anyhow!("component does not support the request: {}", error.message),
    }
}

fn emit_logs(logs: &[WireLog]) {
    for log in logs {
        let from = log.target.as_str();
        let message = log.message.as_str();
        match log.level {
            WireLogLevel::Error => tracing::error!(component_target = from, "{message}"),
            WireLogLevel::Warn => tracing::warn!(component_target = from, "{message}"),
            WireLogLevel::Info => tracing::info!(component_target = from, "{message}"),
            WireLogLevel::Debug => tracing::debug!(component_target = from, "{message}"),
            WireLogLevel::Trace => tracing::trace!(component_target = from, "{message}"),
        }
    }
}
