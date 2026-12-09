//! The text rules of comms v2: subject, discovery query, thread paths, post body, inline body
//! cut, sub-identity composition, hook sub-names and the derived identity parts. Accepted values
//! must be fixed points of their own normalisation and inside their documented limits.
#![no_main]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use arbitrary::Arbitrary;
use basemind::comms::v2::api::{
    MAX_INLINE_BODY_BYTES, MAX_SUBJECT_BYTES, MAX_THREAD_PATHS, MIN_QUERY_CHARS, check_body, inline_body,
    is_path_prefix, normalize_query, normalize_subject, normalize_thread_path, normalize_thread_paths, path_selects,
};
use basemind::comms::v2::identity::{
    IdentityInputs, canonical_root, compose, hook_sub_name, host_part, lexically_clean, repo_part, resolve,
};
use basemind::comms::v2::{Principal, SubName};
use basemind::path::RelPath;
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct Input {
    text: String,
    other: String,
    bytes: Vec<u8>,
    paths: Vec<Vec<u8>>,
    root_tail: Vec<u8>,
}

fn thread_path(bytes: &[u8]) {
    let path = RelPath::from(bytes);
    let Ok(clean) = normalize_thread_path(&path) else {
        return;
    };
    let raw = clean.as_bytes();
    assert!(!raw.is_empty() && !raw.ends_with(b"/") && !raw.contains(&0));
    assert!(
        raw.split(|b| *b == b'/')
            .all(|part| !part.is_empty() && part != b"." && part != b"..")
    );
    assert_eq!(normalize_thread_path(&clean).expect("idempotent"), clean);
    assert!(is_path_prefix(&clean, &clean));
    assert!(path_selects(&clean, std::slice::from_ref(&clean)));
}

fn text_rules(input: &Input) {
    if let Ok(subject) = normalize_subject(&input.text) {
        assert!(!subject.is_empty() && subject.len() <= MAX_SUBJECT_BYTES);
        assert!(!subject.chars().any(char::is_control));
        assert_eq!(subject, subject.trim());
        assert_eq!(normalize_subject(&subject).ok().as_deref(), Some(subject.as_str()));
    }
    if let Ok(query) = normalize_query(&input.text) {
        assert!(query.chars().count() >= MIN_QUERY_CHARS);
    }
    if check_body(&input.text).is_ok() {
        assert!(!input.text.trim().is_empty());
    }
    let (cut, truncated) = inline_body(&input.text);
    assert!(cut.len() <= MAX_INLINE_BODY_BYTES);
    assert!(input.text.starts_with(cut));
    assert_eq!(truncated, input.text.len() > MAX_INLINE_BODY_BYTES);
    assert_eq!(!truncated, cut == input.text);
}

fn identities(input: &Input) {
    let principal = Principal::parse("agent-a").expect("principal");
    if let Ok(actor) = compose(&principal, Some(input.text.as_str())) {
        assert_eq!(actor.principal(), "agent-a");
        assert_eq!(actor.sub().unwrap_or(""), input.text);
    }
    if let Some(name) = hook_sub_name(&input.text, &input.other) {
        assert!(name.as_str().len() <= 32);
        assert!(name.as_str().bytes().any(|b| b != b'-'));
        SubName::parse(name.as_str()).expect("a hook sub-name is a sub-name");
        assert_eq!(hook_sub_name(&input.text, &input.other), Some(name), "deterministic");
    }
    let host = host_part(Some(&input.text));
    assert!(!host.is_empty() && host.len() <= 16);
    assert!(host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    let repo = repo_part(Path::new(OsStr::from_bytes(&input.bytes)));
    assert!(repo.len() <= 24);
    assert!(
        repo.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    );
    let _ = lexically_clean(Path::new(OsStr::from_bytes(&input.bytes)));

    let mut root = b"/nonexistent-fuzz-root/".to_vec();
    root.extend_from_slice(&input.root_tail);
    let root = canonical_root(Path::new(OsStr::from_bytes(&root))).expect("an absolute root is accepted");
    let resolved = resolve(&IdentityInputs {
        env_agent_id: Some(input.text.clone()),
        config_agent_id: Some(input.other.clone()),
        env_host: Some(input.text.clone()),
        root: &root,
    });
    assert!(resolved.rejected.len() <= 2);
    assert_eq!(resolved.notices().len(), resolved.rejected.len());
    if !input.bytes.starts_with(b"/") {
        assert!(
            canonical_root(Path::new(OsStr::from_bytes(&input.bytes))).is_err(),
            "a relative root is refused"
        );
    }
}

fuzz_target!(|input: Input| {
    text_rules(&input);
    thread_path(&input.bytes);
    identities(&input);
    let paths: Vec<RelPath> = input
        .paths
        .iter()
        .map(|bytes| RelPath::from(bytes.as_slice()))
        .collect();
    if let Ok(stored) = normalize_thread_paths(&paths) {
        assert!(stored.len() <= MAX_THREAD_PATHS.min(paths.len()));
        assert!(
            stored.windows(2).all(|pair| pair[0] < pair[1]),
            "sorted and without duplicates"
        );
    }
});
