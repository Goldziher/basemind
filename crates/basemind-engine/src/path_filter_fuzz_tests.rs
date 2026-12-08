//! Properties of the `path` filter: a value without `*` is a byte prefix, a value with `*` is a
//! glob or an error, and no value or path makes the matcher panic.

use proptest::prelude::*;

use super::*;

proptest! {
    #[test]
    fn a_value_without_a_star_is_a_byte_prefix(
        value in "[^*]{0,24}",
        path in prop::collection::vec(any::<u8>(), 0..48),
    ) {
        let filter = PathFilter::parse(&value).expect("a value without `*` always parses");
        prop_assert!(!filter.is_glob());
        prop_assert_eq!(filter.as_str(), value.as_str());
        prop_assert_eq!(filter.matches(&path), path.starts_with(value.as_bytes()));
    }

    #[test]
    fn a_value_with_a_star_is_a_glob_or_an_error_that_names_the_value(
        head in "(?s).{0,12}",
        tail in "(?s).{0,12}",
        path in prop::collection::vec(any::<u8>(), 0..48),
    ) {
        let value = format!("{head}*{tail}");
        match PathFilter::parse(&value) {
            Ok(filter) => {
                prop_assert!(filter.is_glob());
                prop_assert_eq!(filter.as_str(), value.as_str());
                let _ = filter.matches(&path);
            }
            Err(error) => prop_assert!(error.contains(&value), "{error}"),
        }
    }

    #[test]
    fn a_double_star_crosses_directories_and_a_single_star_does_not(
        dirs in prop::collection::vec("[a-z]{1,6}", 1..4),
        file in "[a-z]{1,6}",
    ) {
        let path = format!("{}/{file}.rs", dirs.join("/"));
        let deep = PathFilter::parse("**/*.rs").expect("glob");
        prop_assert!(deep.matches(path.as_bytes()));
        let shallow = PathFilter::parse("*.rs").expect("glob");
        prop_assert!(!shallow.matches(path.as_bytes()), "{path}");
    }
}
