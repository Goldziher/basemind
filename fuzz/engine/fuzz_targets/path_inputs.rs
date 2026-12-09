//! Repository paths: `RelPath` through JSON and msgpack (including the `{"bytes": [..]}` form for a
//! non-UTF-8 path), the user-path normaliser, and the containment checks that gate a file read.
//! Invariants: no panic; a decoded `RelPath` encodes and decodes to itself; a normalised relative
//! key has no `.`, `..` or empty segment and is normalised already; a path `lexical_file` or
//! `contained_file` accepts stays under the root.

#![no_main]

use std::path::{Component, Path};

use basemind_engine::path::{RelPath, contained_file, lexical_file, normalize_query_path};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;

thread_local! {
    static ROOT: tempfile::TempDir = tempfile::tempdir().expect("create the root directory");
}

fn serde_round_trips(data: &[u8], json: bool) {
    if json {
        if let Ok(path) = serde_json::from_slice::<RelPath>(data) {
            let encoded = serde_json::to_vec(&path).expect("a path encodes");
            let back: RelPath = serde_json::from_slice(&encoded).expect("an encoded path decodes");
            assert_eq!(path, back, "a path changed across JSON");
        }
    } else if let Ok(path) = rmp_serde::from_slice::<RelPath>(data) {
        let encoded = rmp_serde::to_vec_named(&path).expect("a path encodes");
        let back: RelPath = rmp_serde::from_slice(&encoded).expect("an encoded path decodes");
        assert_eq!(path, back, "a path changed across msgpack");
    }
}

fn normalised(user_path: &str) {
    let repo_root = Path::new("/repo/root");
    let Some(key) = normalize_query_path(user_path, repo_root) else {
        return;
    };
    assert!(!key.is_empty(), "an empty key for {user_path:?}");
    let relative = !key.starts_with('/');
    let body = key.strip_prefix('/').unwrap_or(&key);
    assert!(
        body.split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".."),
        "key {key:?} of {user_path:?} has a degenerate segment"
    );
    if relative {
        assert_eq!(
            normalize_query_path(&key, repo_root).as_deref(),
            Some(key.as_str()),
            "key {key:?} of {user_path:?} is not normalised"
        );
    }
}

fn contained(bytes: &[u8]) {
    let rel = RelPath::from(bytes);
    ROOT.with(|dir| {
        let root = dir.path();
        if let Ok(joined) = lexical_file(root, &rel) {
            assert!(joined.starts_with(root), "{rel:?} left the root lexically: {joined:?}");
            assert!(
                joined.strip_prefix(root).is_ok_and(|inside| inside
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))),
                "{rel:?} holds a non-plain component: {joined:?}"
            );
        }
        if let Ok(found) = contained_file(root, &rel) {
            let canonical = root.canonicalize().expect("the root exists");
            assert!(
                found.starts_with(root) || found.starts_with(&canonical),
                "{rel:?} escaped through contained_file: {found:?}"
            );
        }
    });
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    match selector % 4 {
        0 => serde_round_trips(body, true),
        1 => serde_round_trips(body, false),
        2 => normalised(&String::from_utf8_lossy(body)),
        _ => contained(body),
    }
});
