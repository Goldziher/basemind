//! A random sequence of agent operations against a real Fjall-backed store, from three agents
//! (two with sub-identities) in one repository: posts into new and existing threads, replies,
//! every inbox read, listings and discovery, joins, leaves, invitations and archives. Ids refer
//! to the few threads and messages the sequence has made, so most operations reach the store
//! instead of being refused at the door.
//!
//! Checked on every read: a page holds at most 100 messages and, past the first, stays inside the
//! response budget; an inline body is never past its cut; a peek twice in a row is the same page.
#![no_main]

use arbitrary::Arbitrary;
use basemind::comms::v2::api::{
    AgentOps, Caller, InboxReply, MAX_INLINE_BODY_BYTES, MAX_LIMIT, RESPONSE_BUDGET_BYTES, message_cost,
};
use basemind::comms::v2::front::{PostFields, inbox_call, post_body};
use basemind::comms::v2::store::test_agents::TestAgents;
use basemind::comms::v2::{Actor, InboxFields, RepoKey, ThreadId, ThreadsCall, ThreadsFields};
use libfuzzer_sys::fuzz_target;

const AGENTS: [&str; 3] = ["agent-a", "agent-b", "agent-c"];
const SUBS: [Option<&str>; 3] = [None, Some("worker"), Some("review-1")];
const THREADS: u32 = 6;
const MAX_OPS: usize = 64;
const BODIES: [&str; 3] = ["hello", "a longer message body that carries some text", "x"];
const SUBJECTS: [&str; 4] = ["topic one", "topic two", "refactor src/auth", "ab"];
const PATHS: [&str; 3] = ["src/auth", "src/comms/v2", "docs"];

#[derive(Arbitrary, Debug, Clone, Copy)]
struct Who {
    agent: u8,
    sub: u8,
}

#[derive(Arbitrary, Debug)]
enum Op {
    NewThread {
        who: Who,
        subject: u8,
        to: Vec<u8>,
        paths: Vec<u8>,
        body: u8,
        big: bool,
    },
    Post {
        who: Who,
        thread: u8,
        body: u8,
    },
    Reply {
        who: Who,
        thread: u8,
        seq: u8,
        body: u8,
    },
    Inbox {
        who: Who,
        thread: Option<u8>,
        id: Option<(u8, u8)>,
        unread: bool,
        peek: bool,
        announce: bool,
        limit: Option<u8>,
        use_cursor: bool,
    },
    List {
        who: Who,
        query: Option<u8>,
        path: Option<u8>,
        archived: bool,
        limit: Option<u8>,
        use_cursor: bool,
    },
    Describe {
        who: Who,
        thread: u8,
    },
    Update {
        who: Who,
        thread: u8,
        action: u8,
        invitee: u8,
    },
}

#[derive(Arbitrary, Debug)]
struct Input {
    ops: Vec<Op>,
}

fn caller(who: Who) -> Caller {
    let agent = AGENTS[usize::from(who.agent) % AGENTS.len()];
    let id = match SUBS[usize::from(who.sub) % SUBS.len()] {
        Some(sub) => format!("{agent}.{sub}"),
        None => agent.to_string(),
    };
    Caller::new(
        Actor::parse(id).expect("actor"),
        RepoKey::parse("path:/repo").expect("repo"),
    )
}

fn thread(n: u8) -> String {
    ThreadId::from_bits(u32::from(n) % THREADS).to_string()
}

fn pick<'a>(items: &[&'a str], n: u8) -> &'a str {
    items[usize::from(n) % items.len()]
}

fn check_page(reply: &InboxReply) {
    assert!(reply.messages.len() <= MAX_LIMIT as usize);
    if reply.messages.len() > 1 {
        let spent: usize = reply.messages.iter().map(message_cost).sum();
        assert!(
            spent <= RESPONSE_BUDGET_BYTES,
            "a page past its first message stays in budget"
        );
    }
    assert!(
        reply
            .messages
            .iter()
            .all(|m| m.body.len() <= MAX_INLINE_BODY_BYTES || reply.messages.len() == 1)
    );
}

fn run(ops: &TestAgents, op: &Op, cursors: &mut std::collections::HashMap<String, String>) {
    match op {
        Op::NewThread {
            who,
            subject,
            to,
            paths,
            body,
            big,
        } => {
            let mut text = pick(&BODIES, *body).to_string();
            if *big {
                text = text.repeat(900);
            }
            let post = post_body(PostFields {
                body: text,
                subject: Some(pick(&SUBJECTS, *subject).to_string()),
                to: to
                    .iter()
                    .take(4)
                    .map(|n| AGENTS[usize::from(*n) % AGENTS.len()].to_string())
                    .collect(),
                paths: paths.iter().take(4).map(|n| pick(&PATHS, *n).to_string()).collect(),
                ..PostFields::default()
            });
            if let Ok(post) = post {
                let _ = ops.post(&caller(*who), post);
            }
        }
        Op::Post { who, thread: t, body } => {
            let post = post_body(PostFields {
                body: pick(&BODIES, *body).to_string(),
                thread: Some(thread(*t)),
                ..PostFields::default()
            });
            if let Ok(post) = post {
                let _ = ops.post(&caller(*who), post);
            }
        }
        Op::Reply {
            who,
            thread: t,
            seq,
            body,
        } => {
            let post = post_body(PostFields {
                body: pick(&BODIES, *body).to_string(),
                reply_to: Some(format!("{}.{}", thread(*t), u32::from(*seq % 5) + 1)),
                ..PostFields::default()
            });
            if let Ok(post) = post {
                let _ = ops.post(&caller(*who), post);
            }
        }
        Op::Inbox {
            who,
            thread: t,
            id,
            unread,
            peek,
            announce,
            limit,
            use_cursor,
        } => {
            let who_key = caller(*who).actor.to_string();
            let call = inbox_call(
                InboxFields {
                    thread: t.map(thread),
                    id: id.map(|(t, seq)| format!("{}.{}", thread(t), u32::from(seq % 5) + 1)),
                    unread: Some(*unread),
                    peek: Some(*peek),
                    wait_secs: None,
                    limit: limit.map(u32::from),
                    cursor: use_cursor.then(|| cursors.get(&who_key).cloned()).flatten(),
                },
                *announce,
            );
            let Ok(call) = call else {
                return;
            };
            let who = caller(*who);
            let Ok(reply) = ops.inbox(&who, call.body.clone()) else {
                return;
            };
            check_page(&reply);
            match reply.next_cursor.as_ref() {
                Some(cursor) => {
                    cursors.insert(who_key, cursor.to_string());
                }
                None => {
                    cursors.remove(&who_key);
                }
            }
            if call.body.kind().is_ok_and(|kind| !kind.writes()) {
                let again = ops
                    .inbox(&who, call.body)
                    .expect("a read that succeeded succeeds again");
                assert_eq!(
                    again.messages, reply.messages,
                    "a read that moves nothing is repeatable"
                );
            }
        }
        Op::List {
            who,
            query,
            path,
            archived,
            limit,
            use_cursor,
        } => {
            let who_key = format!("list:{}", caller(*who).actor);
            let call = ThreadsCall::from_fields(ThreadsFields {
                query: query.map(|n| pick(&SUBJECTS, n).to_string()),
                path: path.map(|n| pick(&PATHS, n).to_string()),
                archived: *archived,
                limit: limit.map(u32::from),
                cursor: use_cursor.then(|| cursors.get(&who_key).cloned()).flatten(),
                ..ThreadsFields::default()
            });
            if let Ok(ThreadsCall::Query(query)) = call
                && let Ok(reply) = ops.threads_query(&caller(*who), query)
            {
                assert!(reply.threads.len() <= MAX_LIMIT as usize);
                match reply.next_cursor {
                    Some(cursor) => {
                        cursors.insert(who_key, cursor.to_string());
                    }
                    None => {
                        cursors.remove(&who_key);
                    }
                }
            }
        }
        Op::Describe { who, thread: t } => {
            let call = ThreadsCall::from_fields(ThreadsFields {
                thread: Some(thread(*t)),
                ..ThreadsFields::default()
            });
            if let Ok(ThreadsCall::Query(query)) = call {
                let _ = ops.threads_query(&caller(*who), query);
            }
        }
        Op::Update {
            who,
            thread: t,
            action,
            invitee,
        } => {
            let mut fields = ThreadsFields {
                thread: Some(thread(*t)),
                ..ThreadsFields::default()
            };
            match action % 4 {
                0 => fields.join = true,
                1 => fields.leave = true,
                2 => fields.archive = true,
                _ => fields.invite = Some(vec![AGENTS[usize::from(*invitee) % AGENTS.len()].to_string()]),
            }
            if let Ok(ThreadsCall::Update(update)) = ThreadsCall::from_fields(fields) {
                let _ = ops.threads_update(&caller(*who), update);
            }
        }
    }
}

fuzz_target!(|input: Input| {
    let ops = TestAgents::new();
    let mut cursors = std::collections::HashMap::new();
    for op in input.ops.iter().take(MAX_OPS) {
        run(&ops, op, &mut cursors);
    }
});
