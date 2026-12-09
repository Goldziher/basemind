//! Unit tests for the comms [`Broker`](super::Broker). Split out of `daemon.rs` (via a
//! `#[cfg(test)] #[path = "daemon_tests.rs"] mod tests;` declaration) to keep `daemon.rs` under
//! the 1000-line `rust-max-lines` cap. `super` here resolves to the `daemon` module.

use super::*;
use crate::comms::v2::api::{InboxBody, PostBody, PostTarget, Principal, SubName, ThreadQuery};

#[path = "daemon_lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "daemon_maintenance_tests.rs"]
mod maintenance_tests;

fn temp_broker() -> (tempfile::TempDir, Arc<Broker>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let agents = super::super::agents_hub::AgentHub::open(dir.path());
    (dir, Arc::new(Broker::new(agents).expect("broker")))
}

/// A link that said hello as `principal` from `root`.
async fn hello(broker: &Broker, principal: &str, root: &std::path::Path) -> Session {
    let mut session = Session::default();
    let welcome = broker
        .handle(
            CommsRequest::Hello {
                proto_ver: PROTO_VER,
                principal: Some(Principal::parse(principal).expect("principal")),
                root: Some(root.to_path_buf()),
                host: None,
            },
            &mut session,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(welcome, CommsResponse::Welcome { .. }), "{welcome:?}");
    session
}

fn new_thread(to: &[&str]) -> PostBody {
    PostBody {
        target: PostTarget::NewThread {
            subject: "topic".to_string(),
            to: to
                .iter()
                .map(|name| crate::comms::v2::api::Actor::parse(*name).expect("actor"))
                .collect(),
            paths: Vec::new(),
        },
        body: "hello".to_string(),
    }
}

#[tokio::test]
async fn hello_rejects_proto_skew() {
    let (_dir, broker) = temp_broker();
    let mut session = Session::default();
    let response = broker
        .handle(
            CommsRequest::Hello {
                proto_ver: PROTO_VER + 1,
                principal: None,
                root: None,
                host: None,
            },
            &mut session,
            &CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(response, CommsResponse::Error { ref code, .. } if code == "proto_skew"),
        "{response:?}"
    );
}

#[tokio::test]
async fn an_agent_request_on_a_link_without_an_identity_is_refused() {
    let (_dir, broker) = temp_broker();
    let mut session = Session::default();
    let response = broker
        .handle(
            CommsRequest::AgentPost {
                sub: None,
                body: new_thread(&["bob"]),
            },
            &mut session,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(response, CommsResponse::AgentRefused(_)), "{response:?}");
}

#[tokio::test]
async fn a_post_on_one_link_reaches_the_inbox_of_another() {
    let (dir, broker) = temp_broker();
    let mut alice = hello(&broker, "alice", dir.path()).await;
    let mut bob = hello(&broker, "bob", dir.path()).await;
    let posted = broker
        .handle(
            CommsRequest::AgentPost {
                sub: None,
                body: new_thread(&["bob"]),
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    let CommsResponse::AgentPosted(reply) = posted else {
        panic!("not posted: {posted:?}");
    };
    assert!(reply.created);

    let read = broker
        .handle(
            CommsRequest::AgentInbox {
                sub: None,
                body: InboxBody::default(),
                wait_secs: 0,
            },
            &mut bob,
            &CancellationToken::new(),
        )
        .await;
    let CommsResponse::AgentRead(inbox) = read else {
        panic!("not read: {read:?}");
    };
    assert_eq!(inbox.messages.len(), 1);
    assert_eq!(inbox.messages[0].from.as_str(), "alice");
    assert_eq!(inbox.messages[0].body, "hello");
}

#[tokio::test]
async fn a_sub_identity_reads_apart_from_its_principal() {
    let (dir, broker) = temp_broker();
    let mut alice = hello(&broker, "alice", dir.path()).await;
    broker
        .handle(
            CommsRequest::AgentPost {
                sub: None,
                body: new_thread(&[]),
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    let read = broker
        .handle(
            CommsRequest::AgentInbox {
                sub: Some(SubName::parse("worker").expect("sub")),
                body: InboxBody::default(),
                wait_secs: 0,
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    let CommsResponse::AgentRead(inbox) = read else {
        panic!("not read: {read:?}");
    };
    assert_eq!(
        inbox.messages.len(),
        1,
        "the parent's post is unread for its sub-identity"
    );
}

#[tokio::test]
async fn a_wait_beyond_the_limit_is_refused_before_it_waits() {
    let (dir, broker) = temp_broker();
    let mut alice = hello(&broker, "alice", dir.path()).await;
    let read = broker
        .handle(
            CommsRequest::AgentInbox {
                sub: None,
                body: InboxBody::default(),
                wait_secs: 41,
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(read, CommsResponse::AgentRefused(CommsError::WaitOutOfRange { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn status_names_the_store_and_the_links_repository() {
    let (dir, broker) = temp_broker();
    let mut alice = hello(&broker, "alice", dir.path()).await;
    broker
        .handle(
            CommsRequest::AgentPost {
                sub: None,
                body: new_thread(&[]),
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    let status = broker
        .handle(CommsRequest::AgentStatus, &mut alice, &CancellationToken::new())
        .await;
    let CommsResponse::AgentStatus(status) = status else {
        panic!("no status: {status:?}");
    };
    assert_eq!(status.state, "open");
    assert!(status.repo.is_some());
    let listed = broker
        .handle(
            CommsRequest::AgentThreads {
                sub: None,
                query: ThreadQuery::default(),
            },
            &mut alice,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(listed, CommsResponse::AgentThreads(_)), "{listed:?}");
}

#[tokio::test]
async fn a_second_hello_on_a_link_is_refused_and_keeps_the_first_identity() {
    let (dir, broker) = temp_broker();
    let mut session = hello(&broker, "alice", dir.path()).await;
    let other = tempfile::tempdir().expect("tempdir");
    let again = broker
        .handle(
            CommsRequest::Hello {
                proto_ver: PROTO_VER,
                principal: Some(Principal::parse("mallory").expect("principal")),
                root: Some(other.path().to_path_buf()),
                host: None,
            },
            &mut session,
            &CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(again, CommsResponse::Error { ref code, .. } if code == "hello_repeated"),
        "{again:?}"
    );
    assert_eq!(session.principal.as_ref().map(Principal::as_str), Some("alice"));
    assert_eq!(session.root.as_deref(), Some(dir.path()));
}

/// A broker over an isolated machine registry in `dir/registry`.
fn broker_with_registry(dir: &std::path::Path) -> Broker {
    let agents = super::super::agents_hub::AgentHub::open(&dir.join("agents"));
    let registry = MachineRegistry::open(&dir.join("registry")).expect("open registry");
    Broker::with_registry(agents, registry)
}

/// Run git in `cwd`, asserting success.
fn git(args: &[&str], cwd: &std::path::Path) {
    let status = crate::testing::git_command()
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

/// The local branch names a `BranchesList` query on `broker` answers for `repo_id`.
async fn listed_branches(broker: &Broker, repo_id: &str) -> Vec<String> {
    let request = CommsRequest::BranchesList {
        repo_id: repo_id.to_string(),
    };
    match broker
        .handle(request, &mut Session::default(), &CancellationToken::new())
        .await
    {
        CommsResponse::Branches { branches } => branches.into_iter().map(|branch| branch.name).collect(),
        other => panic!("BranchesList answered {other:?}"),
    }
}

/// Every `basemind agent` call says hello, the prompt hook included, so a hello from a registered
/// root must neither enumerate the repository nor rewrite the machine registry; the next query
/// still sees what changed in between.
#[tokio::test]
async fn a_hello_from_a_registered_root_enumerates_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let broker = broker_with_registry(dir.path());
    let checkout = dir.path().join("checkout");
    std::fs::create_dir_all(&checkout).expect("mkdir checkout");
    git(&["init", "-q", "-b", "main"], &checkout);
    git(
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
        &checkout,
    );

    hello(&broker, "alice", &checkout).await;
    let snapshot = dir.path().join("registry").join("registry.msgpack");
    assert!(snapshot.is_file(), "the first hello registers the checkout");
    let repo_id = broker.machine_registry.lock().await.workspaces()[0]
        .repo_id
        .clone()
        .expect("a git workspace has a repo id");
    std::fs::remove_file(&snapshot).expect("remove snapshot");

    git(&["branch", "feature"], &checkout);
    hello(&broker, "alice", &checkout).await;
    assert!(
        !snapshot.exists(),
        "a hello from a registered root rewrote the registry"
    );
    let held: Vec<String> = broker
        .machine_registry
        .lock()
        .await
        .branches(&repo_id)
        .into_iter()
        .map(|branch| branch.name)
        .collect();
    assert_eq!(
        held,
        ["main"],
        "a hello from a registered root re-enumerated its branches"
    );

    assert_eq!(
        listed_branches(&broker, &repo_id).await,
        ["feature", "main"],
        "the query after the hello missed the new branch"
    );
}

/// A hello names its root off the wire; one that resolves to the filesystem root is no workspace
/// and is not registered.
#[tokio::test]
async fn a_hello_from_the_filesystem_root_registers_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let broker = broker_with_registry(dir.path());
    hello(&broker, "alice", std::path::Path::new("/usr/..")).await;
    assert!(
        broker.machine_registry.lock().await.workspaces().is_empty(),
        "the filesystem root was registered"
    );
}

/// A hello names its root off the wire; a directory that is no project (no git workdir, no config
/// marker) is refused by the guard `scan` and `serve` apply, so it is not registered either.
#[tokio::test]
async fn a_hello_from_a_directory_that_is_no_project_registers_nothing() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let broker = broker_with_registry(dir.path());
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).expect("mkdir plain");

    hello(&broker, "alice", &plain).await;
    assert!(
        broker.machine_registry.lock().await.workspaces().is_empty(),
        "a directory the root guard refuses was registered"
    );
}

/// A file where a directory must be: neither registry under it can be created.
fn blocked_dir(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"").expect("write blocker");
    blocker
}

#[test]
fn an_unopenable_data_home_falls_back_to_an_empty_registry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = crate::data_root::DataRoot::new(blocked_dir(&dir).join("data"));
    let fallback = dir.path().join("fallback");
    let registry = open_machine_registry(&data, &fallback).expect("the fallback opens");
    assert!(registry.workspaces().is_empty(), "the fallback registry is not empty");
    assert!(
        fallback.is_dir(),
        "the fallback registry was not rooted at {}",
        fallback.display()
    );
}

#[test]
fn an_unopenable_fallback_registry_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let blocker = blocked_dir(&dir);
    let fallback = blocker.join("fallback");
    let error = open_machine_registry(&crate::data_root::DataRoot::new(blocker.join("data")), &fallback)
        .err()
        .expect("neither registry can be created under a file");
    assert_eq!(error.to_string(), "open the fallback machine registry");
    let cause = error
        .downcast_ref::<crate::registry::RegistryError>()
        .expect("the registry error is the cause");
    assert!(
        matches!(cause, crate::registry::RegistryError::Io { path, .. } if *path == fallback),
        "{cause:?}"
    );
}
