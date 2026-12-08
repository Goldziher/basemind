//! The `basemind agent` command line: any argument vector either fails to parse or becomes the
//! same checked request the tool of the same name would build. Never a panic, and a request that
//! is built obeys the limits.
#![no_main]

use arbitrary::Arbitrary;
use basemind::cli::agent::{AgentCmd, inbox_request, post_request, threads_request};
use basemind::comms::v2::api::{MAX_POST_BODY_BYTES, MAX_WAIT_SECS};
use clap::Parser;
use libfuzzer_sys::fuzz_target;

#[derive(Parser, Debug)]
#[command(name = "agent")]
struct Harness {
    #[command(subcommand)]
    cmd: AgentCmd,
}

#[derive(Arbitrary, Debug)]
struct Input {
    subcommand: u8,
    args: Vec<String>,
}

fuzz_target!(|input: Input| {
    let name = ["post", "inbox", "threads", "status", "cleanup", "hook"][usize::from(input.subcommand) % 6];
    let argv = ["agent".to_string(), name.to_string()]
        .into_iter()
        .chain(input.args.into_iter().take(24));
    let Ok(harness) = Harness::try_parse_from(argv) else {
        return;
    };
    match harness.cmd {
        AgentCmd::Post(args) => {
            if let Ok(post) = post_request(args) {
                assert!(post.body.len() <= MAX_POST_BODY_BYTES);
            }
        }
        AgentCmd::Inbox(args) => {
            if let Ok(call) = inbox_request(args) {
                assert!(call.wait.as_secs() <= u64::from(MAX_WAIT_SECS));
            }
        }
        AgentCmd::Threads(args) => {
            let _ = threads_request(args);
        }
        _ => {}
    }
});
