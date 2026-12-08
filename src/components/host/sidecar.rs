//! One live helper child: the sidecar the supervisor drives, and the opener that spawns it.
//!
//! The [`Sidecar`] trait is the supervisor's view of a running component. [`AlefOpener`] is the
//! real one: alef's [`ComponentManager`] spawns the verified executable with its own allowlisted
//! environment, working directory and describe handshake. The supervisor performs basemind's own
//! `describe` on the fresh connection and refuses a component whose identity differs from the
//! verified manifest, because alef's handshake validates alef's descriptor, not this protocol's
//! message.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alef_component_runtime::{
    ComponentError, ComponentManager, LoadedComponent, SidecarRestartEvent, SidecarSession, SidecarSessionSetup,
};
use basemind_component_protocol::sidecar::{CONTRACT, METHOD_CALL, METHOD_DESCRIBE, pack_call};
use basemind_component_protocol::{Configure, Describe, PROTOCOL_VERSION, Request, decode_describe, encode_request};

use super::{HostError, rss};
use crate::components::{HelperSession, Installed, Registry};

/// A running component child.
///
/// Every method takes `&self`: the supervisor calls `invoke` from a worker thread while the
/// watchdog may read the resident set or kill the child from another.
pub trait Sidecar: Send + Sync {
    /// The component's basemind self-description, fresh from the child.
    fn describe(&self) -> Result<Describe, HostError>;
    /// One `call`: the encoded [`Request`] header and the file bytes its ranges index.
    fn invoke(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, HostError>;
    /// How many times alef has respawned this child.
    fn restart_count(&self) -> u32;
    /// The child's resident set in MiB, when the platform makes it readable.
    fn rss_mb(&self) -> Option<u64>;
    /// Kill the child. Alef reaps it on the next call or when its manager is dropped.
    fn stop(&self);
}

/// What a [`HelperOpener`] is asked to spawn.
pub struct OpenRequest<'a> {
    /// The component id the registry verified.
    pub component: &'a str,
    /// The verified install: its object directory holds the executable alef runs.
    pub installed: &'a Installed,
    /// Deadline of one call.
    pub timeout: Duration,
    /// Crashes alef may respawn from before refusing further calls.
    pub restart_budget: u32,
    /// The configuration replayed on every spawn and respawn; `None` sends none.
    pub configure: Option<&'a Configure>,
    /// Host variables passed through on top of alef's allowlist.
    pub env_passthrough: &'a [String],
    /// Alef's restart event, forwarded from the supervisor.
    pub on_restart: Option<SidecarRestartEvent>,
}

/// Spawns one component child. The supervisor holds one; tests hold an in-process fake.
pub trait HelperOpener: Send + Sync {
    /// Start the child and complete alef's describe handshake.
    fn open(&self, request: &OpenRequest<'_>) -> Result<Box<dyn Sidecar>, HostError>;
}

/// The real opener: alef's manager spawns the verified executable for one component.
pub struct AlefOpener {
    registry: Arc<Registry>,
}

impl AlefOpener {
    /// Spawn through `registry`.
    #[must_use]
    pub fn new(registry: Arc<Registry>) -> Self {
        Self { registry }
    }
}

impl HelperOpener for AlefOpener {
    fn open(&self, request: &OpenRequest<'_>) -> Result<Box<dyn Sidecar>, HostError> {
        let session = HelperSession {
            component: request.component.to_owned(),
            restart_budget: request.restart_budget,
            timeout: request.timeout,
            session: request.configure.map(configure_setup),
            on_restart: request.on_restart.clone(),
            env_passthrough: request.env_passthrough.to_vec(),
        };
        let manager = self.registry.helper_manager(&session)?;
        // The entry symbol is a cdylib concept; an executable sidecar ignores it.
        let loaded = manager
            .ensure_contract(request.component, CONTRACT, CONTRACT.as_bytes())
            .map_err(|error| transport(request.component, error, request.timeout))?;
        Ok(Box::new(AlefSidecar {
            component: request.component.to_owned(),
            object_dir: request.installed.path.clone(),
            timeout: request.timeout,
            manager,
            loaded,
        }))
    }
}

/// The session setup alef replays after every spawn and respawn: `Configure`, and a fresh
/// `Hello` is alef's own describe handshake.
fn configure_setup(configure: &Configure) -> SidecarSessionSetup {
    let configure = configure.clone();
    Arc::new(move |session: &SidecarSession| {
        let header = encode_request(&Request::Configure(configure.clone()))
            .map_err(|error| ComponentError::SidecarProtocol(error.to_string()))?;
        let payload = pack_call(&header, &[]).map_err(|error| ComponentError::SidecarProtocol(error.to_string()))?;
        session.invoke(CONTRACT, METHOD_CALL, &payload).map(|_| ())
    })
}

/// A helper child owned by alef's manager.
struct AlefSidecar {
    component: String,
    object_dir: PathBuf,
    /// The call deadline the manager was built with, so a timeout names the bound it missed.
    timeout: Duration,
    /// Kept alive for the child's lifetime; dropping it reaps the child.
    #[allow(dead_code, reason = "its Drop is the reaper; no method reads it")]
    manager: ComponentManager,
    loaded: Arc<LoadedComponent>,
}

impl Sidecar for AlefSidecar {
    fn describe(&self) -> Result<Describe, HostError> {
        let bytes = self
            .loaded
            .invoke_bytes(METHOD_DESCRIBE, &[])
            .map_err(|error| transport(&self.component, error, self.timeout))?;
        Ok(decode_describe(&bytes)?)
    }

    fn invoke(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, HostError> {
        let payload = pack_call(header, body).map_err(|error| HostError::Refused(error.to_string()))?;
        self.loaded
            .invoke_bytes(METHOD_CALL, &payload)
            .map_err(|error| transport(&self.component, error, self.timeout))
    }

    fn restart_count(&self) -> u32 {
        self.manager.sidecar_restart_count(&self.component).unwrap_or(0)
    }

    fn rss_mb(&self) -> Option<u64> {
        rss::resident_mb(&self.object_dir)
    }

    fn stop(&self) {
        rss::kill_helpers(&self.object_dir);
    }
}

/// Map alef's refusal onto the supervisor's vocabulary. A timeout is its own case; everything else
/// that ended the connection is a transport failure the next call respawns from.
fn transport(component: &str, error: ComponentError, timeout: Duration) -> HostError {
    match error {
        ComponentError::SidecarTimeout => HostError::Timeout {
            component: component.to_owned(),
            timeout,
        },
        error => HostError::Transport {
            component: component.to_owned(),
            detail: error.to_string(),
        },
    }
}

/// Whether `describe` names the component the registry verified.
pub(super) fn validate_identity(component: &str, installed: &Installed, describe: &Describe) -> Result<(), HostError> {
    if describe.component != installed.component || describe.version != installed.version {
        return Err(HostError::Identity {
            component: component.to_owned(),
            expected: installed.component.clone(),
            expected_version: installed.version.clone(),
            described: describe.component.clone(),
            version: describe.version.clone(),
        });
    }
    if describe.protocol != PROTOCOL_VERSION {
        return Err(HostError::ProtocolVersion {
            component: component.to_owned(),
            expected: PROTOCOL_VERSION,
            got: describe.protocol,
        });
    }
    Ok(())
}
