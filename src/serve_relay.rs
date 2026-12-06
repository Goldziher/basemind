//! `basemind serve`'s connection to the daemon: one relay session over the daemon's socket,
//! opened again whenever the daemon is replaced.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use basemind::comms::{relay, relay_connect, singleton};

use crate::relay_refusal::RelayRefusal;
use crate::stdio_relay::{self, StopPacing};

/// Keep the MCP host's stdio pipes alive across daemon replacement. The protocol-aware relay tracks
/// initialization and in-flight request IDs, allowing it to reconnect without asking Codex or
/// Claude to recreate the MCP process. The first connection goes through the relay as well, so a
/// daemon that cannot be reached when the session starts is answered for on the host's own pipe
/// instead of ending the process before `initialize` is read.
pub(crate) fn try_serve_relay(
    root: &Path,
    view: &str,
    workspace_id: Option<String>,
    group_id: Option<String>,
) -> Result<()> {
    serve(root, view, workspace_id, group_id, false, None)
}

/// [`try_serve_relay`] for `serve --lead` (ADR-0040): the lead's two tools are answered in this
/// process by [`crate::serve_lead`], everything else is relayed as for a plain `serve`.
#[cfg(unix)]
pub(crate) fn try_serve_lead(
    root: &Path,
    view: &str,
    workspace_id: Option<String>,
    group_id: Option<String>,
    agents_policy: Option<&Path>,
) -> Result<()> {
    serve(root, view, workspace_id, group_id, true, agents_policy)
}

fn serve(
    root: &Path,
    view: &str,
    workspace_id: Option<String>,
    group_id: Option<String>,
    lead: bool,
    agents_policy: Option<&Path>,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;

    let served = runtime.block_on(async move {
        let identity =
            basemind::comms::v2::identity::resolve_for_root(root).context("resolve this session's agent identity")?;
        let agent = Identity {
            principal: identity.principal.clone(),
            host: host_of_session(),
            notices: identity.notices(),
        };
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let view = view.to_owned();
        let pacing = Arc::new(Mutex::new(StopPacing::default()));
        tracing::info!(
            pid = std::process::id(),
            view = %view,
            root = %canonical_root.display(),
            "basemind serve: persistent relay starting"
        );
        let connect = move || {
            open_relay_connection(
                canonical_root.clone(),
                view.clone(),
                workspace_id.clone(),
                group_id.clone(),
                agent.clone(),
                Arc::clone(&pacing),
            )
        };
        #[cfg(unix)]
        if lead {
            let mode = crate::serve_lead::mode(root, identity.principal.clone(), host_of_session(), agents_policy);
            let calls = mode.calls();
            let filtered = crate::serve_lead::run(tokio::io::stdin(), tokio::io::stdout(), mode, |input, output| {
                stdio_relay::run(input, output, connect)
            });
            // A signal ends the relay as end of input would; either way the launched sessions are
            // stopped and waited for here, before the runtime is shut down in the background.
            let served = tokio::select! {
                served = filtered => served,
                () = crate::serve_lead::termination() => Ok(()),
            };
            if let Some(calls) = calls {
                let _ = tokio::task::spawn_blocking(move || calls.shutdown()).await;
            }
            return served.context("run persistent daemon relay");
        }
        let _ = (lead, agents_policy);
        stdio_relay::run(tokio::io::stdin(), tokio::io::stdout(), connect)
            .await
            .context("run persistent daemon relay")
    });
    // The stdin reader is a blocking read on a thread of its own that cannot be cancelled. A relay
    // that ends while the host still holds its pipe open must not wait for that read to return.
    runtime.shutdown_background();
    served
}

/// The harness this session runs in (`BASEMIND_HOST`), when it names one.
fn host_of_session() -> Option<String> {
    std::env::var(basemind::comms::v2::identity::HOST_ENV)
        .ok()
        .filter(|host| !host.is_empty())
}

/// Who this session is, sent in every relay hello (ADR-0021).
#[derive(Clone)]
struct Identity {
    principal: basemind::comms::v2::Principal,
    host: Option<String>,
    notices: Vec<String>,
}

type RelayStream = relay_connect::RelayStream;

/// Connect a relay to the daemon, bringing one up if needed. `pacing` decides whether this attempt
/// may ask an older daemon to make way, and is told when it did.
async fn open_relay_connection(
    root: PathBuf,
    view: String,
    workspace_id: Option<String>,
    group_id: Option<String>,
    agent: Identity,
    pacing: Arc<Mutex<StopPacing>>,
) -> Result<RelayStream> {
    let paths = singleton::resolve_paths().context("resolve comms paths")?;
    let may_ask = pacing.lock().unwrap_or_else(PoisonError::into_inner).may_ask();
    let (ensured, stop_sent) = singleton::ensure_daemon_paced(&paths, may_ask).await;
    if stop_sent {
        pacing.lock().unwrap_or_else(PoisonError::into_inner).asked();
    }
    ensured.context("ensure daemon")?;
    let mut stream = relay_connect::connect_stream(&paths.socket_path)
        .await
        .context("connect to daemon socket")?;
    let hello = relay::RelayHello {
        relay_proto_ver: relay::RELAY_PROTO_VER,
        root,
        workspace_id,
        group_id,
        view,
        principal: agent.principal,
        host: agent.host,
        notices: agent.notices,
        client: relay::RelayClient::Serve,
    };
    let welcome = relay::client_handshake(&mut stream, &hello)
        .await
        .context("relay handshake")?;
    if welcome.relay_proto_ver != relay::RELAY_PROTO_VER {
        return Err(RelayRefusal::ProtoMismatch {
            daemon: welcome.relay_proto_ver,
            client: relay::RELAY_PROTO_VER,
            daemon_version: welcome.daemon_version,
        }
        .into());
    }
    if !welcome.accepted {
        return Err(RelayRefusal::Declined {
            code: welcome.code.unwrap_or_else(|| "unspecified".to_string()),
            detail: welcome.detail,
        }
        .into());
    }
    Ok(stream)
}
