//! Symbol-level change classification: the join of two outlines and the diff hunks between them.

use super::*;
use crate::git::HunkKind;

const RUST: LangId = "rust";
const BASE: &str = "fn kept() -> u32 {\n    1\n}\n\nfn edited() -> u32 {\n    // note\n    2\n}\n\nfn gone() {\n}\n";

fn path() -> RelPath {
    RelPath::from("src/lib.rs")
}

fn changes(old: Option<&str>, new: Option<&str>, hunks: &[Hunk]) -> Vec<ChangedSymbol> {
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    symbol_changes(
        &path(),
        None,
        RUST,
        old.map(str::as_bytes),
        new.map(str::as_bytes),
        hunks,
    )
    .expect("outline")
}

fn kinds(found: &[ChangedSymbol]) -> Vec<(&str, SymbolChangeKind)> {
    found.iter().map(|s| (s.name.as_str(), s.change)).collect()
}

fn hunk(old_start: u32, old_lines: u32, new_start: u32, new_lines: u32) -> Hunk {
    Hunk {
        kind: HunkKind::Modified,
        old_line_start: old_start,
        old_line_count: old_lines,
        new_line_start: new_start,
        new_line_count: new_lines,
        text: String::new(),
    }
}

#[test]
fn an_edited_function_and_an_edited_comment_are_a_body_change_and_a_format_only_change() {
    let head =
        "fn kept() -> u32 {\n    1\n}\n\nfn edited() -> u32 {\n    // note\n    3\n}\n\nfn gone() {\n    // why\n}\n";
    let found = changes(Some(BASE), Some(head), &[]);
    assert_eq!(
        kinds(&found),
        [
            ("edited", SymbolChangeKind::BodyChanged),
            ("gone", SymbolChangeKind::FormatOnly)
        ]
    );
}

#[test]
fn a_changed_signature_is_told_from_a_changed_body() {
    let head = BASE.replace("fn edited() -> u32", "fn edited(x: u32) -> u32");
    let found = changes(Some(BASE), Some(&head), &[]);
    assert_eq!(kinds(&found), [("edited", SymbolChangeKind::SignatureChanged)]);
}

#[test]
fn a_deleted_and_an_added_function_carry_one_span() {
    let head = "fn kept() -> u32 {\n    1\n}\n\nfn edited() -> u32 {\n    // note\n    2\n}\n\nfn fresh() {}\n";
    let found = changes(Some(BASE), Some(head), &[]);
    assert_eq!(
        kinds(&found),
        [("fresh", SymbolChangeKind::Added), ("gone", SymbolChangeKind::Removed)]
    );
    assert_eq!((found[0].old_span, found[0].new_span.is_some()), (None, true));
    assert_eq!(found[1].old_span, Some(LineSpan { start: 10, end: 11 }));
    assert_eq!(found[1].new_span, None);
}

#[test]
fn a_deleted_file_lists_every_symbol_as_removed_and_a_new_file_as_added() {
    let removed = changes(Some(BASE), None, &[]);
    assert_eq!(removed.len(), 3);
    assert!(removed.iter().all(|s| s.change == SymbolChangeKind::Removed));
    let added = changes(None, Some(BASE), &[]);
    assert_eq!(added.len(), 3);
    assert!(added.iter().all(|s| s.change == SymbolChangeKind::Added));
}

#[test]
fn an_unchanged_file_has_no_changed_symbols() {
    assert!(changes(Some(BASE), Some(BASE), &[]).is_empty());
}

#[test]
fn a_hunk_is_joined_with_the_symbol_whose_span_it_overlaps() {
    let head = BASE.replace("    2\n", "    3\n");
    let found = changes(Some(BASE), Some(&head), &[hunk(7, 1, 7, 1), hunk(1, 1, 1, 1)]);
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].hunks,
        [HunkRange {
            old_start: 7,
            old_lines: 1,
            new_start: 7,
            new_lines: 1
        }]
    );
}

#[test]
fn a_pure_insertion_hunk_overlaps_only_the_new_span() {
    let span = LineSpan { start: 5, end: 8 };
    assert!(overlapping(&[hunk(6, 0, 6, 2)], Some(span), None).is_empty());
    assert_eq!(overlapping(&[hunk(6, 0, 6, 2)], None, Some(span)).len(), 1);
}

#[test]
fn unresolved_languages_are_listed_once_and_sorted() {
    let mut seen = Vec::new();
    for file in ["a/b.zzz", "c.zzz", "Makefile", "d/e.aaa"] {
        note_unresolved(&mut seen, file);
    }
    assert_eq!(seen, ["Makefile", "aaa", "zzz"]);
}

fn renamed(old: &str, new: &str) -> Vec<ChangedSymbol> {
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    let from = RelPath::from("src/old.rs");
    symbol_changes(
        &path(),
        Some(&from),
        RUST,
        Some(old.as_bytes()),
        Some(new.as_bytes()),
        &[],
    )
    .expect("outline")
}

#[test]
fn a_renamed_file_pairs_its_symbols_and_marks_the_untouched_ones_moved() {
    let head = BASE.replace("    2\n", "    3\n");
    let found = renamed(BASE, &head);
    assert_eq!(
        kinds(&found),
        [
            ("kept", SymbolChangeKind::Moved),
            ("edited", SymbolChangeKind::BodyChanged),
            ("gone", SymbolChangeKind::Moved)
        ]
    );
    assert!(found.iter().all(|s| s.old_path == Some(RelPath::from("src/old.rs"))));
}

#[test]
fn a_changed_symbol_carries_a_stable_id_and_its_container() {
    let source = "mod inner {\n    pub fn run(x: u32) {}\n}\nfn top() {}\n";
    let head = source.replace("pub fn run(x: u32) {}", "pub fn run(x: u32) { let _ = 1; }");
    let before = changes(Some(source), Some(&head), &[]);
    let again = changes(Some(source), Some(&head.replace("let _ = 1", "let _ = 2")), &[]);
    let run = before.iter().find(|s| s.name == "run").expect("run changed");
    assert_eq!(run.symbol_id.len(), 32);
    assert_eq!(
        run.symbol_id,
        again.iter().find(|s| s.name == "run").expect("run").symbol_id
    );
    assert!(run.container.is_some(), "{run:?}");
    assert!(
        changes(Some(source), Some(&format!("{source}fn top2() {{}}\n")), &[])[0]
            .container
            .is_none()
    );
}
