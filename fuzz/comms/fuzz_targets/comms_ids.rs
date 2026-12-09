//! Every comms v2 identifier grammar: thread ids (`t-xxxxxx`), message ids (`<thread>.<seq>`),
//! actors (`<principal>[.<sub>]`), principals, sub-names, replay keys, repository keys and the
//! store's agent id. Whatever parses must print back to the input and parse again to the same
//! value; whatever is refused must echo no more than the bounded prefix.
#![no_main]

use std::fmt::Display;
use std::path::Path;
use std::str::FromStr;

use basemind::comms::ids::AgentId;
use basemind::comms::v2::ids::bounded_echo;
use basemind::comms::v2::{Actor, MessageId, Principal, ReplayKey, RepoKey, SubName, ThreadId};
use libfuzzer_sys::fuzz_target;

const MAX_ECHO: usize = 160;

fn round_trips<T>(text: &str)
where
    T: FromStr + Display + PartialEq + std::fmt::Debug + serde::Serialize + serde::de::DeserializeOwned,
    T::Err: std::fmt::Debug,
{
    let Ok(value) = text.parse::<T>() else {
        return;
    };
    assert_eq!(value.to_string(), text, "a parsed id prints as it was written");
    assert_eq!(text.parse::<T>().expect("parses again"), value);
    let json = serde_json::to_string(&value).expect("an id serializes");
    assert_eq!(serde_json::from_str::<T>(&json).expect("an id deserializes"), value);
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let text = text.as_ref();

    round_trips::<ThreadId>(text);
    round_trips::<MessageId>(text);
    round_trips::<Actor>(text);
    round_trips::<Principal>(text);
    round_trips::<SubName>(text);
    round_trips::<ReplayKey>(text);
    round_trips::<RepoKey>(text);

    if let Ok(thread) = ThreadId::parse(text) {
        assert_eq!(ThreadId::from_bits(thread.bits()), thread, "bits invert from_bits");
        let first = MessageId::new(thread.clone(), 1).expect("sequence 1 is valid");
        assert_eq!(MessageId::parse(&first.to_string()).expect("parses"), first);
    }
    if let Ok(message) = MessageId::parse(text) {
        assert!(message.seq() >= 1);
        assert_eq!(message.thread().as_str().len(), 8);
    }
    if let Ok(actor) = Actor::parse(text) {
        Principal::parse(actor.principal()).expect("an actor's principal is a principal");
        match actor.sub() {
            Some(sub) => {
                SubName::parse(sub).expect("an actor's sub is a sub-name");
                assert_eq!(text, format!("{}.{sub}", actor.principal()));
            }
            None => assert_eq!(text, actor.principal()),
        }
        let sub = actor.sub().map(|sub| SubName::parse(sub).expect("sub"));
        let rebuilt = Actor::new(&actor.principal_id(), sub.as_ref()).expect("recomposes");
        assert_eq!(rebuilt, actor);
    }
    if let Ok(key) = RepoKey::from_root(Path::new(text)) {
        assert!(key.is_path_keyed());
    }
    let _ = AgentId::parse(text);
    let _ = serde_json::from_str::<AgentId>(text);

    let echoed = bounded_echo(text);
    assert!(echoed.len() <= MAX_ECHO);
    assert!(text.starts_with(&echoed));

    if let Some(bytes) = data.get(..4) {
        let bits = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let id = ThreadId::from_bits(bits);
        assert_eq!(id.bits(), bits & (ThreadId::SPACE - 1));
        assert_eq!(ThreadId::parse(id.as_str()).expect("a minted id parses"), id);
    }
});
