use super::*;

fn fresh_db() -> (tempfile::TempDir, IndexDb) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = IndexDb::open(dir.path()).expect("open the index");
    (dir, db)
}

fn paths(owed: &[&str]) -> ResolveOwed {
    ResolveOwed::Paths(owed.iter().map(|rel| (*rel).to_owned()).collect())
}

#[test]
fn a_fresh_index_owes_nothing() {
    let (_dir, db) = fresh_db();
    assert_eq!(db.resolve_owed(), ResolveOwed::Nothing);
    assert!(!db.resolve_dirty());
}

#[test]
fn owed_paths_accumulate_sorted_and_without_duplicates() {
    let (_dir, db) = fresh_db();
    db.owe_resolve_paths(["src/b.ts", "src/a.ts"]).expect("owe");
    db.owe_resolve_paths(["src/a.ts", "src/c.ts"]).expect("owe more");
    assert_eq!(db.resolve_owed(), paths(&["src/a.ts", "src/b.ts", "src/c.ts"]));
    assert!(db.resolve_dirty());

    db.set_resolve_dirty(false).expect("clear");
    assert_eq!(db.resolve_owed(), ResolveOwed::Nothing);
}

#[test]
fn a_mark_of_unknown_extent_is_never_narrowed() {
    let (_dir, db) = fresh_db();
    db.set_resolve_dirty(true).expect("mark");
    db.owe_resolve_paths(["src/a.ts"]).expect("owe");
    db.extend_owed_resolve_paths(["src/b.ts"]).expect("extend");
    assert_eq!(db.resolve_owed(), ResolveOwed::Unknown);
}

#[test]
fn extending_leaves_a_clear_mark_clear_and_grows_a_named_one() {
    let (_dir, db) = fresh_db();
    db.extend_owed_resolve_paths(["src/importer.ts"])
        .expect("extend a clear mark");
    assert_eq!(db.resolve_owed(), ResolveOwed::Nothing);

    db.owe_resolve_paths(["src/changed.ts"]).expect("owe");
    db.extend_owed_resolve_paths(["src/importer.ts"]).expect("extend");
    assert_eq!(db.resolve_owed(), paths(&["src/changed.ts", "src/importer.ts"]));
}

#[test]
fn an_owed_set_past_the_bound_or_empty_becomes_unknown() {
    let (_dir, db) = fresh_db();
    let many: Vec<String> = (0..=MAX_OWED_PATHS).map(|i| format!("src/f{i}.ts")).collect();
    db.owe_resolve_paths(many.iter().map(String::as_str)).expect("owe many");
    assert_eq!(db.resolve_owed(), ResolveOwed::Unknown);

    let (_dir, db) = fresh_db();
    db.owe_resolve_paths(std::iter::empty()).expect("owe none");
    assert_eq!(db.resolve_owed(), ResolveOwed::Unknown);
}

#[test]
fn a_mark_that_does_not_decode_owes_an_unknown_change() {
    let cases: [(&str, Vec<u8>); 5] = [
        ("the mark of an index from before the paths", vec![MARK_UNKNOWN]),
        ("a paths mark naming none", vec![MARK_PATHS]),
        ("a truncated length", vec![MARK_PATHS, 0, 0]),
        ("a length past the end", vec![MARK_PATHS, 0, 0, 0, 9, b'a']),
        ("a path that is not UTF-8", vec![MARK_PATHS, 0, 0, 0, 1, 0xff]),
    ];
    for (name, mark) in cases {
        assert_eq!(ResolveOwed::decode(&mark), ResolveOwed::Unknown, "{name}");
    }
    let named = encode_paths(&["a/b.rs".to_owned(), "c.rs".to_owned()]);
    assert_eq!(ResolveOwed::decode(&named), paths(&["a/b.rs", "c.rs"]));
}
