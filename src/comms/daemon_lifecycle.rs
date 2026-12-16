//! Admission accounting for persistent clients and non-destructive user-requested shutdown.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::daemon::{Broker, LifecycleState, RelayGuard};
use super::daemon_guards::HandshakeGuard;
use super::daemon_http::HttpActivityGuard;
use super::protocol::CommsResponse;

/// How long an accepted `Stop` waits for the passive work it cancelled (see
/// [`Broker::begin_passive_work`]) to end before it answers; the drain goes on past it.
const PASSIVE_DRAIN_GRACE: Duration = Duration::from_secs(10);

/// How often an accepted `Stop` looks whether the passive work has ended.
const PASSIVE_DRAIN_POLL: Duration = Duration::from_millis(25);

impl Broker {
    /// Register an established MCP relay unless shutdown has already started.
    pub async fn try_register_relay(self: &Arc<Self>) -> Option<RelayGuard> {
        let registry = self.registry.lock().await;
        if matches!(registry.state, LifecycleState::Draining | LifecycleState::Stopped) {
            return None;
        }
        self.relay_count.fetch_add(1, Ordering::SeqCst);
        Some(RelayGuard { broker: self.clone() })
    }

    /// Count a relay link as being set up, from its accept until the guard drops: when its session
    /// is registered by [`Broker::try_register_relay`], or when it is turned down. Setting a
    /// session up opens the workspace and can take seconds, during which the link is not yet a
    /// relay; without this count a `Stop` arriving then is accepted, and the session it was about
    /// to serve finds its daemon gone. Take the guard before the handshake's first await.
    pub fn begin_relay_handshake(self: &Arc<Self>) -> HandshakeGuard {
        self.relay_handshakes.fetch_add(1, Ordering::SeqCst);
        HandshakeGuard { broker: self.clone() }
    }

    /// Stamp HTTP activity for an accepted connection unless shutdown has already started. The
    /// caller drops the guard at once: a connection does not pin the daemon, a request does.
    pub async fn try_begin_http_connection(self: &Arc<Self>) -> Option<HttpActivityGuard> {
        let registry = self.registry.lock().await;
        if matches!(registry.state, LifecycleState::Draining | LifecycleState::Stopped) {
            return None;
        }
        Some(self.begin_http_request())
    }

    /// Refuse a user-requested stop while it would disconnect another persistent client or cut off
    /// work a client waits on (a forwarded rescan, a blob sweep, a git-history sync a client requested).
    /// Work no client waits on (a hosted workspace's catch-up and embedding passes, its own syncs) never refuses it: the drain
    /// a stop starts cancels those passes, and the answer waits, up to [`PASSIVE_DRAIN_GRACE`], for
    /// them to end.
    pub(super) async fn on_stop(&self) -> CommsResponse {
        {
            let mut registry = self.registry.lock().await;
            let relays = self.relay_count.load(Ordering::SeqCst) + self.relay_handshakes.load(Ordering::SeqCst);
            let http = self.http_inflight.load(Ordering::SeqCst);
            let work = self.blocking_work();
            if relays + http + work != 0 {
                return CommsResponse::Error {
                    code: "daemon_busy".to_string(),
                    message: format!(
                        "refusing to stop while persistent clients or work are active \
                         (relays={relays}, http={http}, work={work})"
                    ),
                };
            }
            registry.state = LifecycleState::Draining;
        }
        // The passes are told to stop first and the shutdown signal goes out after they have ended,
        // so the answer is on its way before the accept loop and the runtime come down. ~keep
        self.cancel_drained_work();
        self.await_passive_work(PASSIVE_DRAIN_GRACE).await;
        self.signal_shutdown();
        CommsResponse::Ok
    }

    /// Wait until no passive work is in flight, at most `grace`.
    async fn await_passive_work(&self, grace: Duration) {
        let deadline = tokio::time::Instant::now() + grace;
        while self.passive_inflight() != 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(PASSIVE_DRAIN_POLL).await;
        }
    }

    /// Enter the Draining state and fire the accept-loop
    /// shutdown signal so the front-end stops accepting. Firing the signal is what makes a `Stop`
    /// RPC (and SIGTERM/idle-reap/ownership-loss, which all route here) actually terminate the
    /// daemon rather than merely notify connected clients. Idempotent — repeated drains re-send
    /// `true`, which the watch receiver already holds.
    pub async fn begin_drain(&self) {
        self.registry.lock().await.state = LifecycleState::Draining;
        self.finish_drain().await;
    }

    /// The tail shared by [`Broker::begin_drain`] and [`Broker::try_begin_idle_drain`]: cancel
    /// in-flight scans, then fire the accept-loop shutdown signal.
    pub(super) async fn finish_drain(&self) {
        self.cancel_drained_work();
        self.signal_shutdown();
    }

    /// Cancel what a drain stops: in-flight scans and waiting agent reads.
    fn cancel_drained_work(&self) {
        // Trip the scan token FIRST: a mid-flight rescan must start winding down before the ~keep
        // runtime teardown, or the teardown blocks on it. ~keep
        self.scan_cancel.cancel();
        // A waiting `agent_inbox` can wait 40 s, longer than the drain grace: end it now. ~keep
        self.agents.shut_down();
    }

    /// Fire the accept-loop shutdown signal.
    fn signal_shutdown(&self) {
        if let Some(shutdown) = self.shutdown.get() {
            let _ = shutdown.send(true);
        }
    }

    /// Drop every hosted read stack once the front-end has stopped. Each stack holds the broker and
    /// the workspace pool as its hosts, a cycle that otherwise kept the comms store and every open
    /// workspace store alive until the process exited, past the release of the daemon lock.
    pub async fn shed_hosted_stacks(&self) {
        let shed = self.workspaces.shed_read_stacks().await;
        if shed > 0 {
            tracing::info!(shed, "comms: released hosted read stacks for shutdown");
        }
    }

    /// Current lifecycle state.
    pub async fn state(&self) -> LifecycleState {
        self.registry.lock().await.state
    }
}
