//! The JSON bodies of `agent_post`, `agent_inbox` and `agent_threads` as an MCP client sends them,
//! run against a real Fjall-backed store in a temporary directory. The first byte picks the tool
//! and the calling session; the rest is the request body. The store is reused across inputs so
//! that later requests meet threads, members and read positions earlier ones made, and is reopened
//! fresh every few hundred inputs to keep it small.
#![no_main]

use std::cell::RefCell;
use std::time::Duration;

use basemind::comms::v2::front::Session;
use basemind::comms::v2::store::test_agents::TestAgents;
use basemind::comms::v2::{Caller, CommsError, InboxBody, InboxReply, Principal, RepoKey};
use basemind::mcp::agent_tools::{
    AgentInboxParams, AgentPostParams, AgentThreadsParams, run_agent_inbox, run_agent_post, run_agent_threads,
};
use libfuzzer_sys::fuzz_target;

const REOPEN_EVERY: u32 = 400;

thread_local! {
    static STORE: RefCell<(TestAgents, u32)> = RefCell::new((TestAgents::new(), 0));
}

fn no_wait(_: &Caller, _: InboxBody, _: Duration) -> Result<InboxReply, CommsError> {
    Err(CommsError::Backend {
        detail: "the fuzz target does not wait".to_string(),
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, json)) = data.split_first() else {
        return;
    };
    let principal = Principal::parse(if selector & 0b100 == 0 { "agent-a" } else { "agent-b" }).expect("principal");
    let repo = RepoKey::parse("path:/repo").expect("repo");
    let session = Session {
        principal: &principal,
        repo: &repo,
        replay_key: None,
        notices: &[],
    };
    STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.1 += 1;
        if store.1 >= REOPEN_EVERY {
            *store = (TestAgents::new(), 0);
        }
        let ops = &store.0;
        match selector & 0b11 {
            0 => {
                if let Ok(params) = serde_json::from_slice::<AgentPostParams>(json)
                    && let Ok(reply) = run_agent_post(ops, &session, params)
                {
                    serde_json::to_vec(&reply).expect("a reply serializes");
                }
            }
            1 => {
                if let Ok(params) = serde_json::from_slice::<AgentInboxParams>(json)
                    && let Ok(reply) = run_agent_inbox(ops, &session, params, &no_wait)
                {
                    serde_json::to_vec(&reply).expect("a reply serializes");
                }
            }
            _ => {
                if let Ok(params) = serde_json::from_slice::<AgentThreadsParams>(json)
                    && let Ok(reply) = run_agent_threads(ops, &session, params)
                {
                    serde_json::to_vec(&reply).expect("a reply serializes");
                }
            }
        }
    });
});
