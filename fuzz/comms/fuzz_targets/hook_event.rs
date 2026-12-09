//! The JSON a host hands `basemind agent hook` on stdin. A hook must never break the call it
//! watches, so any bytes are answered or ignored; an answer must carry a valid sub-name and keep
//! every other field of the tool input.
#![no_main]

use basemind::cli::agent::hook::{HookEvent, Injection, event_name, pre_tool_use, run_for};
use basemind::comms::v2::SubName;
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    for event in [HookEvent::PreToolUse, HookEvent::Name] {
        for injection in [None, Some(Injection::Plain), Some(Injection::WithAllow)] {
            let mut out = Vec::new();
            run_for(event, injection, &mut &data[..], &mut out).expect("a hook never fails on its input");
        }
    }
    let _ = Injection::for_host(std::str::from_utf8(data).ok());

    let Ok(parsed) = serde_json::from_slice::<Value>(data) else {
        return;
    };
    if let Some(name) = event_name(&parsed) {
        SubName::parse(name.as_str()).expect("a hook name is a sub-name");
    }
    for injection in [Injection::Plain, Injection::WithAllow] {
        let Some(answer) = pre_tool_use(&parsed, injection) else {
            continue;
        };
        let updated = &answer["hookSpecificOutput"]["updatedInput"];
        let name = updated["as"].as_str().expect("the injected `as` is text");
        SubName::parse(name).expect("the injected `as` is a sub-name");
        if let Some(original) = parsed.get("tool_input").and_then(Value::as_object) {
            for (key, value) in original.iter().filter(|(key, _)| key.as_str() != "as") {
                assert_eq!(&updated[key.as_str()], value, "the tool input is kept");
            }
        }
    }
});
