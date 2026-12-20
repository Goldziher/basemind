use super::*;

#[test]
fn an_unset_or_blank_value_takes_the_default() {
    for raw in [None, Some(""), Some("  ")] {
        assert_eq!(
            FlushBound::parse(raw).bytes(),
            Some(DEFAULT_FLUSH_BOUND_MB * MIB),
            "{raw:?}"
        );
    }
}

#[test]
fn a_whole_number_of_mebibytes_sets_the_bound() {
    assert_eq!(FlushBound::parse(Some(" 16 ")).bytes(), Some(16 * MIB));
}

#[test]
fn an_unparseable_value_falls_back_to_the_default() {
    for raw in ["lots", "-3", "1.5"] {
        assert_eq!(
            FlushBound::parse(Some(raw)).bytes(),
            Some(DEFAULT_FLUSH_BOUND_MB * MIB),
            "{raw}"
        );
    }
}

#[test]
fn zero_turns_settling_off() {
    let bound = FlushBound::parse(Some("0"));
    assert_eq!(bound.bytes(), None);
    assert!(!bound.exceeded(u64::MAX));
}

#[test]
fn only_bytes_past_the_bound_exceed_it() {
    let bound = FlushBound::parse(Some("8"));
    assert!(!bound.exceeded(8 * MIB));
    assert!(bound.exceeded(8 * MIB + 1));
}

#[test]
fn an_oversized_value_saturates_instead_of_overflowing() {
    assert_eq!(FlushBound::parse(Some("18446744073709551615")).bytes(), Some(u64::MAX));
}

#[test]
fn settling_an_idle_index_flushes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = IndexDb::open(dir.path()).expect("open");

    assert_eq!(settle(&db, FlushBound::parse(Some("1"))), 0);
    assert_eq!(settle(&db, FlushBound::parse(Some("0"))), 0);
}
