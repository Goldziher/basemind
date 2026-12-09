//! Properties of repository paths: serde keeps every byte string, the user-path normaliser yields
//! only plain keys, and the lexical containment check admits nothing that climbs out.

use std::path::{Component, Path};

use proptest::prelude::*;

use super::*;

const ROOT: &str = "/repo/root";

/// Path-shaped text: segments of letters, `.`, `..`, empty segments and a leading `/` or `./`.
fn user_path() -> impl Strategy<Value = String> {
    let segment = prop_oneof![
        "[a-z]{1,6}",
        Just(".".to_string()),
        Just("..".to_string()),
        Just(String::new()),
        Just("repo".to_string()),
        Just("root".to_string()),
    ];
    (
        prop::sample::select(vec!["", "/", "./", "../", "/repo/root/", "/repo/"]),
        prop::collection::vec(segment, 0..8),
    )
        .prop_map(|(lead, segments)| format!("{lead}{}", segments.join("/")))
}

fn assert_plain_segments(key: &str) -> Result<(), TestCaseError> {
    let body = key.strip_prefix('/').unwrap_or(key);
    for part in body.split('/') {
        prop_assert!(
            !part.is_empty() && part != "." && part != "..",
            "key {key:?} has segment {part:?}"
        );
    }
    Ok(())
}

proptest! {
    #[test]
    fn a_path_of_any_bytes_survives_json_and_msgpack(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let path = RelPath::from(bytes);
        let json = serde_json::to_vec(&path).expect("encode JSON");
        prop_assert_eq!(&serde_json::from_slice::<RelPath>(&json).expect("decode JSON"), &path);
        let packed = rmp_serde::to_vec_named(&path).expect("encode msgpack");
        prop_assert_eq!(&rmp_serde::from_slice::<RelPath>(&packed).expect("decode msgpack"), &path);
    }

    #[test]
    fn a_utf8_path_is_a_plain_string_on_the_wire(text in "(?s).{0,32}") {
        let json = serde_json::to_string(&RelPath::from(text.as_str())).expect("encode");
        prop_assert_eq!(json, serde_json::to_string(&text).expect("encode the string"));
    }

    #[test]
    fn decoding_any_json_or_msgpack_as_a_path_returns_a_value_or_an_error(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = serde_json::from_slice::<RelPath>(&bytes);
        let _ = rmp_serde::from_slice::<RelPath>(&bytes);
    }

    #[test]
    fn a_normalised_key_is_made_of_plain_segments(path in user_path()) {
        // A Windows device or UNC prefix (`//./a`) is part of the key by design, not a segment.
        prop_assume!(!Path::new(&path).components().any(|c| matches!(c, Component::Prefix(_))));
        if let Some(key) = normalize_query_path(&path, Path::new(ROOT)) {
            prop_assert!(!key.is_empty());
            assert_plain_segments(&key)?;
        }
    }

    #[test]
    fn a_normalised_relative_key_is_normalised_already(path in user_path()) {
        if let Some(key) = normalize_query_path(&path, Path::new(ROOT)).filter(|key| !key.starts_with('/')) {
            prop_assert_eq!(normalize_query_path(&key, Path::new(ROOT)), Some(key));
        }
    }

    #[test]
    fn a_relative_path_that_climbs_out_has_no_key(depth in 0usize..4, extra in 1usize..3) {
        let climb = "../".repeat(depth + extra);
        let path = format!("{}{climb}x", "a/".repeat(depth));
        prop_assert_eq!(normalize_query_path(&path, Path::new(ROOT)), None);
    }

    #[test]
    fn the_lexical_check_admits_only_plain_paths_under_the_root(bytes in prop::collection::vec(prop_oneof![
        Just(b'/'), Just(b'.'), Just(b'a'), Just(b'b'), any::<u8>(),
    ], 0..24)) {
        let rel = RelPath::from(bytes);
        let root = Path::new(ROOT);
        if let Ok(joined) = lexical_file(root, &rel) {
            let inside = joined.strip_prefix(root).expect("a joined path is under the root");
            prop_assert!(inside.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir)));
            prop_assert!(!rel.is_empty() && !rel.is_external());
        }
    }
}
