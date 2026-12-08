//! Properties of the checks an archive import trusts: an accepted entry path stays inside the tree
//! it is unpacked under, an accepted id is one directory name, and a blob name is the one the store
//! writes.

use std::path::{Component, Path};

use proptest::prelude::*;

use super::*;

fn archive_path() -> impl Strategy<Value = String> {
    let segment = prop_oneof![
        "[a-z0-9]{1,6}",
        Just(".".to_string()),
        Just("..".to_string()),
        Just(String::new()),
        Just("a\\b".to_string()),
        Just("C:".to_string()),
    ];
    (
        prop::sample::select(vec!["", "/", "./", "../"]),
        prop::collection::vec(segment, 0..6),
    )
        .prop_map(|(lead, segments)| format!("{lead}{}", segments.join("/")))
}

proptest! {
    #[test]
    fn an_accepted_entry_path_is_plain_and_stays_under_its_base(path in archive_path()) {
        if safe_relative(&path) {
            prop_assert!(Path::new(&path).components().all(|part| matches!(part, Component::Normal(_))));
            prop_assert!(!path.contains('\\') && !path.is_empty());
            let base = Path::new("/staging");
            prop_assert!(base.join(&path).starts_with(base));
        }
    }

    #[test]
    fn any_path_text_is_judged_without_a_panic(path in "(?s).{0,64}") {
        let _ = safe_relative(&path);
        let _ = entry_name(Path::new(&path));
    }

    #[test]
    fn an_accepted_entry_name_is_the_path_without_escapes(path in archive_path()) {
        if let Ok(name) = entry_name(Path::new(&path)) {
            prop_assert!(Path::new(&name).components().all(|part| matches!(part, Component::Normal(_))));
        }
    }

    #[test]
    fn an_accepted_id_is_one_plain_directory_name(id in "(?s).{0,140}") {
        if safe_id("id", &id).is_ok() {
            prop_assert!(id.chars().count() <= 128);
            prop_assert!(id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')));
            let components: Vec<_> = Path::new(&id).components().collect();
            prop_assert!(matches!(components.as_slice(), [Component::Normal(_)]), "{id:?}");
        }
    }

    #[test]
    fn the_name_the_store_writes_for_a_blob_is_a_blob_name(hash in any::<[u8; 32]>(), tier in 0usize..4) {
        let tier = crate::store_blob_backend::BlobTier::ALL[tier];
        let name = format!("{}{}", crate::hashing::hex(&hash), tier.suffix());
        prop_assert!(is_blob_name(&name), "{name}");
        prop_assert!(!is_blob_name(&name.to_uppercase()), "{name}");
        prop_assert!(!is_blob_name(&format!("x/{name}")), "{name}");
        prop_assert!(!is_blob_name(&format!("{name}.tmp")), "{name}");
    }

    #[test]
    fn any_text_is_judged_a_blob_name_without_a_panic(name in "(?s).{0,100}") {
        let _ = is_blob_name(&name);
    }
}
