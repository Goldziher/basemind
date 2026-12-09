//! The flat tool and CLI fields turned into typed requests: `agent_post`, `agent_inbox` (plain
//! and announcing) and `agent_threads`. Whatever is accepted must satisfy the limits the checks
//! exist to enforce; whatever is refused must be an error, never a panic.
#![no_main]

use std::time::Duration;

use arbitrary::Arbitrary;
use basemind::comms::v2::api::{MAX_POST_BODY_BYTES, MAX_RECIPIENTS, MAX_THREAD_PATHS, MAX_WAIT_SECS, check_body};
use basemind::comms::v2::front::{PostFields, inbox_call, post_body};
use basemind::comms::v2::{InboxFields, InboxSelect, PostTarget, ReadKind, ThreadsCall, ThreadsFields};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
enum Input {
    Post {
        body: String,
        thread: Option<String>,
        reply_to: Option<String>,
        subject: Option<String>,
        to: Vec<String>,
        paths: Vec<String>,
    },
    Inbox {
        thread: Option<String>,
        id: Option<String>,
        unread: Option<bool>,
        peek: Option<bool>,
        wait_secs: Option<u32>,
        limit: Option<u32>,
        cursor: Option<String>,
        announce: bool,
    },
    Threads {
        query: Option<String>,
        path: Option<String>,
        thread: Option<String>,
        join: bool,
        leave: bool,
        invite: Option<Vec<String>>,
        archive: bool,
        archived: bool,
        limit: Option<u32>,
        cursor: Option<String>,
    },
}

fn post(
    body: String,
    thread: Option<String>,
    reply_to: Option<String>,
    subject: Option<String>,
    to: Vec<String>,
    paths: Vec<String>,
) {
    let Ok(post) = post_body(PostFields {
        body,
        thread,
        reply_to,
        subject,
        to,
        paths,
    }) else {
        return;
    };
    check_body(&post.body).expect("an accepted body passes the body check");
    assert!(post.body.len() <= MAX_POST_BODY_BYTES);
    if let PostTarget::NewThread { to, paths, subject } = &post.target {
        assert!(to.len() <= MAX_RECIPIENTS);
        assert!(paths.len() <= MAX_THREAD_PATHS);
        assert!(!subject.is_empty() && !subject.chars().any(char::is_control));
    }
}

fn inbox(fields: InboxFields, announce: bool) {
    let Ok(call) = inbox_call(fields, announce) else {
        return;
    };
    assert!(call.wait <= Duration::from_secs(u64::from(MAX_WAIT_SECS)));
    let kind = call.body.kind().expect("an accepted call has a kind");
    if !call.wait.is_zero() {
        assert!(!matches!(call.body.select, InboxSelect::Message(_)));
        assert!(call.body.unread, "a wait is only for an unread read");
    }
    if kind == ReadKind::ById || kind.writes() {
        assert!(call.body.cursor.is_none(), "this read takes no cursor");
    }
}

fuzz_target!(|input: Input| match input {
    Input::Post {
        body,
        thread,
        reply_to,
        subject,
        to,
        paths,
    } => post(body, thread, reply_to, subject, to, paths),
    Input::Inbox {
        thread,
        id,
        unread,
        peek,
        wait_secs,
        limit,
        cursor,
        announce,
    } => inbox(
        InboxFields {
            thread,
            id,
            unread,
            peek,
            wait_secs,
            limit,
            cursor,
        },
        announce,
    ),
    Input::Threads {
        query,
        path,
        thread,
        join,
        leave,
        invite,
        archive,
        archived,
        limit,
        cursor,
    } => {
        let _ = ThreadsCall::from_fields(ThreadsFields {
            query,
            path,
            thread,
            join,
            leave,
            invite,
            archive,
            archived,
            limit,
            cursor,
        });
    }
});
