//! The component host and helper supervisor (ADR-0063, #848).
//!
//! `basemind-component-protocol` is the vocabulary and alef's runtime is the transport; this
//! module is the host that sits between them. A [`Supervisor`] owns one helper session per
//! component, spawns it from the verified install the [`Registry`](crate::components::Registry)
//! produced, watches its memory and its deadline, and reaps it when it goes idle or when the scan
//! or daemon ends. A [`HelperProxy`] is the engine-facing value: it implements
//! [`FileResolver`](basemind_engine::intel::file_resolver::FileResolver) over the supervisor, so the
//! resolve pass can hold a helper behind the same seam it holds the built-in engines.
//!
//! What alef already provides and this module deliberately does not duplicate (ADR-0063 point 3):
//! the spawn from a verified executable, the cleared environment with a fixed allowlist, the working
//! directory (the component's verified object directory), the protocol-1 describe handshake checked
//! against the manifest, protocol-2 framing with deadlines, the restart budget, and replay of the
//! session setup after every spawn and respawn. What is basemind's: one session per component, the
//! idle exit, batching into 256-file / 8 MiB calls, the memory watchdog, the `memory` and
//! `unavailable` degradations, the per-scan restart budget, and folding the replies' `reads` into
//! `resolver_io`.
//!
//! Two limits worth stating plainly:
//!
//! * **stderr.** Alef starts a sidecar with stderr inherited, so a helper's diagnostics go wherever
//!   the daemon's stderr goes. Redirecting it into a per-component log file needs an alef spawn
//!   option that the pinned release does not have; the supervisor does not duplicate the spawn to
//!   get it.
//! * **cancel.** Alef's transport has no cancel channel (ADR-0063 point 4). A request past its
//!   deadline is cancelled the only way the protocol allows: the child is killed and the session
//!   respawns within its budget on the next call.
//! * **one child per component.** Alef keys a sidecar by component and gives it the verified object
//!   directory as its working directory, so a second child per (component, workspace root) would
//!   run the same binary in the same directory and differ only in the batches it is sent. Sessions
//!   are therefore keyed by component; a root-scoped `Configure` (once #850 has one) is what would
//!   make a per-root child meaningful.

mod admission;
mod documents;
mod proxy;
mod rss;
mod semantic;
mod sidecar;
mod supervisor;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod fault_tests;
#[cfg(test)]
mod tests;

use std::time::Duration;

pub use admission::{HelperMemoryProbe, probe_setting};
pub use documents::DocumentHelperProxy;
/// Only the daemon reads a fallback reason back, and only a comms build has one.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub(crate) use proxy::component_in_reason;
pub use proxy::{HelperProxy, ModuleHelperProxy};
#[cfg(feature = "intelligence")]
pub use semantic::RerankHelperProxy;
pub use semantic::SemanticHelperProxy;
pub use sidecar::{AlefOpener, HelperOpener, OpenRequest, Sidecar};
pub use supervisor::{
    BatchInput, BatchReply, DocumentInput, EmbedReply, ExtractReply, NerReply, RerankReply, Supervisor,
    SupervisorOptions,
};

/// Most files one helper call carries.
pub const MAX_BATCH_FILES: usize = 256;

/// Most file bytes one helper call carries, below alef's 16 MiB frame cap.
pub const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// Helper calls the supervisor keeps in flight at once, absent a per-component override.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 2;

/// Deadline of one helper call, absent a per-component override.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a helper may sit unused before it is stopped, absent a per-component override.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(300);

/// Crashes one helper may recover from per scan, absent a per-component override (ADR-0063;
/// issue #848's default).
pub const DEFAULT_RESTART_BUDGET: u32 = 2;

/// The runtime limits of the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Most files one call carries.
    pub max_batch_files: usize,
    /// Most file bytes one call carries; a single larger file is declined rather than sent.
    pub max_batch_bytes: usize,
    /// Calls kept in flight at once.
    pub max_in_flight: usize,
    /// Deadline of one call. A child that lets it pass unanswered is killed.
    pub request_timeout: Duration,
    /// How long a helper may sit unused before it is stopped.
    pub idle_exit: Duration,
    /// Crashes each component may recover from per scan.
    pub restart_budget: u32,
    /// Resident-set ceiling of one helper, in MiB. `None` (the default when the companion index
    /// gives none) leaves the helper unmeasured; a reading the platform cannot take never kills.
    pub memory_mb: Option<u64>,
    /// The worker budget sent with every batch, so helper and host do not oversubscribe; `0` lets
    /// the helper use its own default.
    pub threads: u16,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_batch_files: MAX_BATCH_FILES,
            max_batch_bytes: MAX_BATCH_BYTES,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            idle_exit: DEFAULT_IDLE_EXIT,
            restart_budget: DEFAULT_RESTART_BUDGET,
            memory_mb: None,
            threads: 0,
        }
    }
}

/// A per-component override of [`Limits`]; `None` keeps the supervisor's value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComponentLimits {
    /// Resident-set ceiling of this helper, in MiB.
    pub memory_mb: Option<u64>,
    /// Idle exit for this helper.
    pub idle_exit: Option<Duration>,
    /// Calls kept in flight for this helper.
    pub max_in_flight: Option<usize>,
    /// Deadline of one call to this helper.
    pub request_timeout: Option<Duration>,
}

impl ComponentLimits {
    /// The effective limits for one component.
    #[must_use]
    pub fn resolve(&self, base: &Limits) -> Limits {
        Limits {
            max_in_flight: self.max_in_flight.unwrap_or(base.max_in_flight).max(1),
            request_timeout: self.request_timeout.unwrap_or(base.request_timeout),
            idle_exit: self.idle_exit.unwrap_or(base.idle_exit),
            memory_mb: self.memory_mb.or(base.memory_mb),
            ..base.clone()
        }
    }
}

/// What the supervisor could not do.
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The registry could not produce or verify the component.
    #[error(transparent)]
    Registry(#[from] crate::components::RegistryError),
    /// The component is unusable for the rest of this scan: its install failed earlier.
    #[error("component `{component}` is unavailable: {detail}")]
    Unavailable {
        /// The component.
        component: String,
        /// Why it cannot be used.
        detail: String,
    },
    /// A message did not encode or decode.
    #[error("component protocol: {0}")]
    Protocol(#[from] basemind_component_protocol::ProtocolError),
    /// The component answered `describe` with an identity other than the verified manifest's.
    #[error(
        "component `{component}` described itself as `{described}` version {version}, but the verified \
         manifest is `{expected}` version {expected_version}"
    )]
    Identity {
        /// The component the supervisor asked for.
        component: String,
        /// The manifest's component id.
        expected: String,
        /// The manifest's version.
        expected_version: String,
        /// What the child said.
        described: String,
        /// The version the child said.
        version: String,
    },
    /// The child spoke a protocol version this core does not.
    #[error("component `{component}` speaks basemind protocol {got}, this core speaks {expected}")]
    ProtocolVersion {
        /// The component.
        component: String,
        /// This core's protocol version.
        expected: u16,
        /// The version the child declared.
        got: u16,
    },
    /// The transport failed: the child exited, a frame broke, or alef refused the spawn.
    #[error("component `{component}` failed: {detail}")]
    Transport {
        /// The component.
        component: String,
        /// Alef's message.
        detail: String,
    },
    /// A call passed its deadline unanswered; the child has been killed.
    #[error("component `{component}` did not answer within {timeout:?}; it was killed")]
    Timeout {
        /// The component.
        component: String,
        /// The deadline it missed.
        timeout: Duration,
    },
    /// The helper's resident set passed its ceiling; it has been killed and degraded.
    #[error("component `{component}` used {used_mb} MiB, over its {limit_mb} MiB ceiling; it was killed")]
    MemoryCeiling {
        /// The component.
        component: String,
        /// The reading that tripped the ceiling.
        used_mb: u64,
        /// The configured ceiling.
        limit_mb: u64,
    },
    /// The component spent its restart budget for this scan.
    #[error("component `{component}` crashed {restarts} times this scan, its budget; it is unavailable")]
    RestartBudget {
        /// The component.
        component: String,
        /// The crashes counted.
        restarts: u32,
    },
    /// The supervisor refuses the request before any call.
    #[error("{0}")]
    Refused(String),
}

/// The fix a notice names when a helper passed its memory ceiling.
pub(crate) const RAISE_MEMORY_FIX: &str =
    "raise `memory_mb` under `[components.limits]` in basemind.toml to let it run";

/// The fix a notice names when a helper missed its deadline.
pub(crate) const RAISE_DEADLINE_FIX: &str =
    "raise `deadline_secs` under `[components.limits]` in basemind.toml to let it finish";

impl HostError {
    /// Whether the failure killed the child, so the next call must spawn a fresh one.
    ///
    /// Only a transport failure is a crash worth retrying a member for: a deadline the helper
    /// missed and a memory ceiling it passed are degraded where they happened, and respawning
    /// under the same condition would only spend the budget.
    #[must_use]
    pub fn is_crash(&self) -> bool {
        matches!(self, Self::Transport { .. })
    }

    /// This failure worded for the answer that fell back to the built-in engine: the failure, then
    /// the fix when it is not an install. A spent budget is cured by raising the limit, not by
    /// installing again, so its notice names `[components.limits]` and never the install command
    /// (the daemon reads that command as the cue to install in the background).
    #[must_use]
    pub fn notice(&self) -> String {
        match self {
            Self::MemoryCeiling { .. } => format!("{self}; {RAISE_MEMORY_FIX}"),
            Self::Timeout { .. } => format!("{self}; {RAISE_DEADLINE_FIX}"),
            _ => self.to_string(),
        }
    }

    /// The `degraded` reason this failure records, in the wire's vocabulary.
    #[must_use]
    pub fn degrade(&self) -> &'static str {
        match self {
            Self::Timeout { .. } => "timeout",
            Self::MemoryCeiling { .. } => "memory",
            Self::RestartBudget { .. }
            | Self::Unavailable { .. }
            | Self::Registry(_)
            | Self::Identity { .. }
            | Self::ProtocolVersion { .. } => "unavailable",
            Self::Protocol(_) | Self::Transport { .. } | Self::Refused(_) => "error",
        }
    }
}
