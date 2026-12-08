//! Cursors: opaque text a client sends back. Any text is accepted by the type and judged where it
//! is used, so this checks the judgement: a cursor that is accepted for a listing has exactly one
//! spelling (the one the daemon issues for that position), and one issued for another listing,
//! actor or mode is refused.
#![no_main]

use arbitrary::Arbitrary;
use basemind::comms::v2::cursor::{Cursor, PagedRead, ThreadListing};
use basemind::comms::v2::{Actor, RepoKey, ThreadId};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct Input {
    text: String,
    actor: String,
    other_actor: String,
    thread: Option<u8>,
    history: bool,
    archived: bool,
    query: Option<String>,
    position: u64,
}

fuzz_target!(|input: Input| {
    let actor = Actor::parse("agent-a").expect("actor");
    let repo = RepoKey::parse("path:/repo").expect("repo");
    let thread = input.thread.map(|n| ThreadId::from_bits(u32::from(n) % 4));
    let read = if input.history {
        PagedRead::History
    } else {
        PagedRead::Peek
    };
    let listing = ThreadListing {
        actor: &actor,
        repo: &repo,
        query: input.query.as_deref(),
        path: None,
        archived: input.archived,
    };

    let cursor = Cursor::from_wire(input.text.clone());
    assert_eq!(cursor.as_str(), input.text);
    if let Ok(position) = cursor.inbox_position(&actor, thread.as_ref(), read) {
        let issued = Cursor::for_inbox(&actor, thread.as_ref(), read, position);
        assert_eq!(issued.as_str(), input.text, "an accepted inbox cursor is canonical");
    }
    if let Ok(position) = cursor.threads_position(&listing) {
        let issued = Cursor::for_threads(&listing, position);
        assert_eq!(issued.as_str(), input.text, "an accepted listing cursor is canonical");
    }
    let _ = serde_json::from_str::<Cursor>(&input.text);

    let issued = Cursor::for_inbox(&actor, thread.as_ref(), read, input.position);
    assert_eq!(
        issued
            .inbox_position(&actor, thread.as_ref(), read)
            .expect("own cursor"),
        input.position
    );
    let other_read = if input.history {
        PagedRead::Peek
    } else {
        PagedRead::History
    };
    assert!(issued.inbox_position(&actor, thread.as_ref(), other_read).is_err());
    assert!(
        issued.threads_position(&listing).is_err(),
        "an inbox cursor is not a listing cursor"
    );

    let listed = Cursor::for_threads(&listing, input.position);
    assert_eq!(listed.threads_position(&listing).expect("own cursor"), input.position);
    assert!(listed.inbox_position(&actor, thread.as_ref(), read).is_err());
    let flipped = ThreadListing {
        archived: !input.archived,
        ..listing
    };
    assert!(
        listed.threads_position(&flipped).is_err(),
        "archived is part of the binding"
    );

    if let (Ok(a), Ok(b)) = (
        Actor::parse(input.actor.as_str()),
        Actor::parse(input.other_actor.as_str()),
    ) {
        if a != b {
            let theirs = Cursor::for_inbox(&b, thread.as_ref(), read, input.position);
            assert!(theirs.inbox_position(&a, thread.as_ref(), read).is_err());
        }
    }
});
