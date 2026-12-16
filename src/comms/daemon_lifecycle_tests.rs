//! Lifecycle tests split from `daemon_tests.rs` to keep both source files under the line cap.

use super::*;

#[tokio::test]
async fn stop_refuses_to_disconnect_another_live_link() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let active_relay = broker
        .try_register_relay()
        .await
        .expect("active broker accepts a relay");
    let stop_client = broker.register_link();

    let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert!(
        matches!(refused, CommsResponse::Error { ref code, .. } if code == "daemon_busy"),
        "a stop request must not tear down another agent's live relay: {refused:?}"
    );
    assert_eq!(broker.state().await, LifecycleState::Starting);

    drop(active_relay);
    let accepted = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert_eq!(accepted, CommsResponse::Ok);
    assert_eq!(broker.state().await, LifecycleState::Draining);
    drop(stop_client);
}

#[tokio::test]
async fn stop_refuses_to_disconnect_an_active_http_connection() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let active_http = broker
        .try_begin_http_connection()
        .await
        .expect("active broker accepts an HTTP connection");

    let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert!(
        matches!(refused, CommsResponse::Error { ref code, .. } if code == "daemon_busy"),
        "a stop request must not tear down an active HTTP connection: {refused:?}"
    );
    assert_eq!(broker.state().await, LifecycleState::Starting);

    drop(active_http);
    let accepted = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert_eq!(accepted, CommsResponse::Ok);
    assert_eq!(broker.state().await, LifecycleState::Draining);
}

/// A relay link that has sent its preamble and nothing more is a session being set up. A `Stop`
/// arriving then must be refused, as it is for a session already registered; once the link is gone
/// the same `Stop` is accepted.
#[tokio::test]
async fn stop_is_refused_while_a_relay_session_is_still_being_set_up() {
    use tokio::io::AsyncWriteExt as _;

    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let (mut client, server) = tokio::io::duplex(4096);
    client
        .write_all(&crate::comms::relay::RELAY_MAGIC)
        .await
        .expect("send the relay preamble");
    let handshake = broker.clone().serve_relay_connection(server, broker.register_link());
    tokio::pin!(handshake);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut handshake)
            .await
            .is_err(),
        "the handshake waits for the hello"
    );

    let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert!(
        matches!(refused, CommsResponse::Error { ref code, .. } if code == "daemon_busy"),
        "a stop must not be accepted under a session being set up: {refused:?}"
    );
    assert_ne!(broker.state().await, LifecycleState::Draining);

    drop(client);
    handshake.await;
    assert_eq!(
        broker.handle(CommsRequest::Stop, &mut session, &tx).await,
        CommsResponse::Ok,
        "a handshake that ended without a session no longer holds the daemon"
    );
}

/// A relay link that never sends its hello (a suspended client, a half-open pipe) must not hold
/// the daemon for good: every `Stop` would be refused and no newer build could ever replace it.
/// The link is dropped once the handshake's time is up, whether it stalled before or after the
/// preamble.
#[tokio::test(start_paused = true)]
async fn a_relay_link_that_never_sends_its_hello_stops_holding_the_daemon() {
    use tokio::io::AsyncWriteExt as _;

    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    for preamble in [&crate::comms::relay::RELAY_MAGIC[..], &[]] {
        let (mut client, server) = tokio::io::duplex(4096);
        client.write_all(preamble).await.expect("send the preamble");
        let handshake = broker.clone().serve_relay_connection(server, broker.register_link());
        tokio::pin!(handshake);
        let nearly = crate::comms::relay::HELLO_TIMEOUT - Duration::from_secs(1);
        assert!(
            tokio::time::timeout(nearly, &mut handshake).await.is_err(),
            "a client slow to send its hello is waited for"
        );
        let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
        assert!(
            matches!(refused, CommsResponse::Error { ref code, .. } if code == "daemon_busy"),
            "{refused:?}"
        );

        tokio::time::timeout(Duration::from_secs(2), &mut handshake)
            .await
            .expect("the link is dropped when the handshake's time is up");
        drop(client);
    }
    assert_eq!(
        broker.handle(CommsRequest::Stop, &mut session, &tx).await,
        CommsResponse::Ok,
        "the stalled links no longer hold the daemon"
    );
}

/// The other order of the same race: the daemon accepted a `Stop` first. The session is told the
/// daemon is draining, which its relay retries against the successor.
#[tokio::test]
async fn a_relay_handshake_that_loses_to_a_stop_is_declined_as_draining() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let workspace = tempfile::tempdir().expect("workspace");
    crate::store::init_isolated_cache();
    std::fs::write(workspace.path().join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("mark the workspace root");
    assert_eq!(
        broker.handle(CommsRequest::Stop, &mut session, &tx).await,
        CommsResponse::Ok
    );

    let (mut client, server) = tokio::io::duplex(4096);
    let serving = tokio::spawn(broker.clone().serve_relay_connection(server, broker.register_link()));
    let hello = crate::comms::relay::RelayHello {
        relay_proto_ver: crate::comms::relay::RELAY_PROTO_VER,
        root: workspace.path().to_path_buf(),
        workspace_id: None,
        group_id: None,
        view: crate::store::VIEW_WORKING.to_string(),
        principal: crate::comms::v2::Principal::parse("claude-code").expect("principal"),
        host: None,
        notices: Vec::new(),
        client: crate::comms::relay::RelayClient::Serve,
    };
    let welcome = crate::comms::relay::client_handshake(&mut client, &hello)
        .await
        .expect("the daemon answers the handshake");
    assert!(!welcome.accepted);
    assert_eq!(
        welcome.code.as_deref(),
        Some(crate::comms::relay::decline::DAEMON_DRAINING),
        "{welcome:?}"
    );
    serving.await.expect("the relay task ends");
}

/// Work no client waits on (a hosted workspace's catch-up or embedding pass, a git-history sync)
/// does not refuse a `Stop`: the stop cancels the passes and answers once they have ended.
#[tokio::test]
async fn stop_cancels_client_less_passes_and_waits_for_them_to_end() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let pass = broker.begin_owned_work();
    assert_eq!(broker.work_inflight(), 1);

    let stop = broker.handle(CommsRequest::Stop, &mut session, &tx);
    tokio::pin!(stop);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut stop)
            .await
            .is_err(),
        "the stop waits for the pass it cancelled"
    );
    assert!(broker.scan_cancel.is_cancelled(), "the stop cancels the passes");
    assert_eq!(broker.state().await, LifecycleState::Draining);

    drop(pass);
    assert_eq!(stop.await, CommsResponse::Ok);
    assert_eq!(broker.work_inflight(), 0);
}

/// A hosted workspace's own git-history sync is passive work too, and a sweep or a rescan a client
/// waits on is not: only the latter refuses the stop.
#[tokio::test]
async fn stop_is_refused_for_work_a_client_waits_on_but_not_for_a_history_sync() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();

    let sync = broker.begin_passive_work();
    let waited_on = broker.begin_work();
    let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert!(
        matches!(refused, CommsResponse::Error { ref code, ref message } if code == "daemon_busy" && message.contains("work=1")),
        "only the work a client waits on is counted: {refused:?}"
    );
    assert!(!broker.scan_cancel.is_cancelled());

    drop(waited_on);
    let stop = broker.handle(CommsRequest::Stop, &mut session, &tx);
    tokio::pin!(stop);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut stop)
            .await
            .is_err(),
        "a history sync is waited for, not a reason to refuse"
    );
    drop(sync);
    assert_eq!(stop.await, CommsResponse::Ok);
}

/// An accepted `Stop` fires the shutdown signal only once the passive work it cancelled has ended,
/// so the `Ok` reply is not raced by the teardown the signal starts.
#[tokio::test]
async fn stop_signals_shutdown_only_after_the_passive_work_ended() {
    let (_dir, broker) = temp_broker();
    let (shutdown, mut signal) = tokio::sync::watch::channel(false);
    broker.install_shutdown(shutdown);
    let tx = CancellationToken::new();
    let mut session = Session::default();
    let pass = broker.begin_owned_work();

    let stop = broker.handle(CommsRequest::Stop, &mut session, &tx);
    tokio::pin!(stop);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut stop)
            .await
            .is_err()
    );
    assert!(broker.scan_cancel.is_cancelled());
    assert!(!*signal.borrow_and_update(), "no shutdown while a pass still runs");

    drop(pass);
    assert_eq!(stop.await, CommsResponse::Ok);
    assert!(
        *signal.borrow_and_update(),
        "the signal follows the reply's precondition"
    );
}

/// A client-requested git-history sync waits on its reply, so it is blocking work: a `Stop` is
/// refused while it runs, as for any work a client waits on (ADR-0045 rule 1).
#[tokio::test]
async fn stop_is_refused_while_a_client_requested_history_sync_runs() {
    let (_dir, broker) = temp_broker();
    let tx = CancellationToken::new();
    let mut session = Session::default();

    let sync = broker.begin_work();
    assert_eq!(broker.blocking_work(), 1);
    assert_eq!(broker.passive_inflight(), 0);
    let refused = broker.handle(CommsRequest::Stop, &mut session, &tx).await;
    assert!(
        matches!(refused, CommsResponse::Error { ref code, .. } if code == "daemon_busy"),
        "{refused:?}"
    );
    drop(sync);
    assert_eq!(broker.blocking_work(), 0);
}

/// The blocking count is its own counter: mixed passive and blocking units never read as the
/// difference of two loads.
#[test]
fn the_blocking_count_is_independent_of_the_passive_count() {
    let (_dir, broker) = temp_broker();
    let first = broker.begin_work();
    let passive = broker.begin_passive_work();
    let second = broker.begin_work();
    assert_eq!(
        (
            broker.blocking_work(),
            broker.passive_inflight(),
            broker.work_inflight()
        ),
        (2, 1, 3)
    );
    drop(passive);
    assert_eq!(
        (
            broker.blocking_work(),
            broker.passive_inflight(),
            broker.work_inflight()
        ),
        (2, 0, 2)
    );
    drop(first);
    drop(second);
    assert_eq!((broker.blocking_work(), broker.work_inflight()), (0, 0));
}
