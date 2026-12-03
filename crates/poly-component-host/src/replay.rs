//! The session a sidecar child is given after it is respawned.
//!
//! alef restarts a dead or hung child from the verified executable, but a new process has none of
//! the session the old one had: no [`Init`](poly_component_protocol::Request::Init) and none of the
//! configs registered with [`RegisterConfig`](poly_component_protocol::Request::RegisterConfig).
//! When a restart budget is configured, [`ComponentManager::with_sidecar_session`] is the seam for
//! replaying them, and this module records what a [`Connection`](crate::Connection) sent so it can
//! be replayed.
//!
//! Config ids are allocated process-wide rather than per connection (see
//! [`Connection`](crate::Connection)), so the registry here can be shared by every sidecar of one
//! host: a child is replayed every config its siblings registered, each under an id none of them
//! reuses. Registering a config is idempotent, so a sibling's extra entries cost a few bytes and
//! are ignored by the engines that do not read them.
//!
//! [`ComponentManager::with_sidecar_session`]: alef_component_runtime::ComponentManager::with_sidecar_session

use std::sync::{Arc, Mutex, PoisonError};

use alef_component_runtime::{ComponentError, SidecarSession, SidecarSessionSetup};
use poly_component_protocol::decode_response;
use poly_component_protocol::sidecar::{CONTRACT, METHOD_CALL, pack_call};

/// The `Init` and `RegisterConfig` headers a sidecar child must receive to serve the host again.
#[derive(Default)]
pub(crate) struct SessionReplay {
    init: Mutex<Option<Vec<u8>>>,
    configs: Mutex<Vec<Vec<u8>>>,
}

impl SessionReplay {
    /// Remember the encoded `Init` request that opened the session.
    pub(crate) fn record_init(&self, header: &[u8]) {
        *self.init.lock().unwrap_or_else(PoisonError::into_inner) = Some(header.to_vec());
    }

    /// Remember an encoded `RegisterConfig` request. Called once per accepted registration; a
    /// config re-registered under a new id keeps its old entry too, which is harmless.
    pub(crate) fn record_config(&self, header: &[u8]) {
        self.configs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(header.to_vec());
    }

    /// The session setup every manager of one host installs on alef.
    pub(crate) fn setup(self: &Arc<Self>) -> SidecarSessionSetup {
        let replay = Arc::clone(self);
        Arc::new(move |session| replay.run(session))
    }

    /// Replay the recorded session on `session`: `Init` first, then every registered config.
    ///
    /// The calls go through the session rather than a component handle, as alef requires: the
    /// connection is not yet marked running while setup is in progress, so a call through the
    /// ordinary path would deadlock on the respawn it is part of. A failed replay stops the
    /// connection and fails the call that triggered the respawn.
    fn run(&self, session: &SidecarSession<'_>) -> Result<(), ComponentError> {
        let mut entries = Vec::new();
        if let Some(init) = self
            .init
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .cloned()
        {
            entries.push(init);
        }
        entries.extend(
            self.configs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        for header in entries {
            let payload = pack_call(&header, &[])
                .map_err(|error| ComponentError::SidecarProtocol(format!("packing a replayed call: {error}")))?;
            let bytes = session.invoke(CONTRACT, METHOD_CALL, &payload)?;
            let response = decode_response(&bytes).map_err(|error| {
                ComponentError::SidecarProtocol(format!("decoding a replayed session call: {error}"))
            })?;
            if let Err(error) = response.result {
                return Err(ComponentError::SidecarProtocol(format!(
                    "replaying the session failed: {}",
                    error.message
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poly_component_protocol::{PROTOCOL_VERSION, Request, WireLogLevel, WireValue, encode_request};

    fn config(id: u32) -> Vec<u8> {
        encode_request(&Request::RegisterConfig {
            id,
            config: WireValue::Table(Vec::new()),
        })
        .unwrap()
    }

    #[test]
    fn every_registration_is_kept_in_order() {
        let replay = SessionReplay::default();
        replay.record_init(
            &encode_request(&Request::Init {
                protocol: PROTOCOL_VERSION,
                host_version: "test".into(),
                threads: 1,
                stack_size: 1,
                max_log_level: WireLogLevel::Debug,
            })
            .unwrap(),
        );
        replay.record_config(&config(7));
        replay.record_config(&config(8));

        assert!(replay.init.lock().unwrap_or_else(PoisonError::into_inner).is_some());
        let configs = replay.configs.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0], config(7));
        assert_eq!(configs[1], config(8));
    }
}
