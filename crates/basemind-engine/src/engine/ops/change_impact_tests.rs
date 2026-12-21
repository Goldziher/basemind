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

/// Dependents need the index of each symbol's revision: a synthetic repo with a base commit, a head
/// commit that removes a function, and both views scanned.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;
    use crate::engine::error::EngineError;
    use crate::engine::ops::graph_report::tests::{scanned_workspace, write};
    use crate::engine::ops::impact_calls::is_caller;
    use crate::engine::refs::calls::{index_for_refs, run_find_callers};
    use crate::engine::rev_source::tests::{commit, empty_repo};
    use crate::engine::types::change_impact::DependentCaller;
    use crate::engine::types::refs::{FindCallersParams, FindCallersResponse};
    use crate::scanner::{EmbedMode, ScanSource, scan};
    use crate::store::{Store, view_name_for_rev};

    const LIB: &str = "mod a;\nmod b;\nmod b_tests;\n";
    const BASE_A: &str = "pub fn gone() {}\npub fn kept() -> u32 { 1 }\n";
    const HEAD_A: &str = "pub fn kept() -> u32 { 2 }\n";
    const B: &str = "use crate::a::gone;\npub fn caller() { gone(); }\n";
    const B_TESTS: &str = "use crate::a::gone;\nfn it() { gone(); }\n";

    fn scan_revision(root: &std::path::Path, sha: &str) {
        let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));
        let mut store = Store::open(root, &view_name_for_rev(&sha[..7])).expect("rev store");
        scan(
            root,
            &mut store,
            &crate::config::Config::with_defaults(),
            ScanSource::Rev {
                repo: repo.clone(),
                sha: sha.to_string(),
            },
            EmbedMode::Deferred,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("scan the revision view");
    }

    /// The base commit's sha, the head commit's, and a workspace scanned at head, with the base
    /// revision view scanned.
    fn fixture() -> (tempfile::TempDir, Workspace, String, String) {
        fixture_with(true)
    }

    /// [`fixture`], the base revision view scanned only when `scan_base`.
    fn fixture_with(scan_base: bool) -> (tempfile::TempDir, Workspace, String, String) {
        crate::store::init_isolated_cache();
        let dir = empty_repo();
        let root = dir.path();
        commit(
            root,
            &[
                ("basemind.toml", b""),
                ("Cargo.toml", b"[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n"),
                ("src/lib.rs", LIB.as_bytes()),
                ("src/a.rs", BASE_A.as_bytes()),
                ("src/b.rs", B.as_bytes()),
                ("src/b_tests.rs", B_TESTS.as_bytes()),
            ],
            "base",
        );
        let base = crate::git::Repo::discover(root)
            .expect("repo")
            .resolve_rev("HEAD")
            .expect("base sha");
        if scan_base {
            scan_revision(root, &base);
        }
        write(root, "src/a.rs", HEAD_A);
        commit(root, &[], "head");
        let head = crate::git::Repo::discover(root)
            .expect("repo")
            .resolve_rev("HEAD")
            .expect("head sha");
        let ws = scanned_workspace(root, true);
        (dir, ws, base, head)
    }

    #[test]
    fn a_removed_symbol_reads_its_callers_and_importers_from_the_base_index() {
        let (_dir, ws, base, head) = fixture();
        let changes = ws.change_impact("HEAD~1..HEAD").expect("impact");
        let gone = changes
            .symbols
            .iter()
            .find(|symbol| symbol.name == "gone")
            .expect("gone is removed");
        assert_eq!(gone.change, SymbolChangeKind::Removed);
        let dependents = gone.dependents.as_ref().expect("the base index answers");
        assert_eq!(
            (dependents.side.as_str(), dependents.revision.as_str()),
            ("base", base.as_str())
        );
        assert_eq!(
            dependents.callers,
            [
                DependentCaller {
                    path: RelPath::from("src/b.rs"),
                    line: 2
                },
                DependentCaller {
                    path: RelPath::from("src/b_tests.rs"),
                    line: 2
                },
            ]
        );
        // A revision view is scanned for content, not resolved, so it holds the call sites that make
        // the test bucket but no file-edge rows.
        assert!(dependents.importers.is_empty(), "{:?}", dependents.importers);
        assert_eq!(dependents.tests, [RelPath::from("src/b_tests.rs")]);

        let kept = changes
            .symbols
            .iter()
            .find(|symbol| symbol.name == "kept")
            .expect("kept changed");
        let dependents = kept.dependents.as_ref().expect("the head index answers");
        assert_eq!(dependents.side, "head");
        assert_eq!(dependents.revision, head);
        assert_eq!(
            dependents.importers,
            [RelPath::from("src/b.rs"), RelPath::from("src/b_tests.rs")]
        );
        assert_eq!(dependents.tests, [RelPath::from("src/b_tests.rs")]);
    }

    #[test]
    fn an_indexed_revision_answers_the_dependents_of_a_removed_symbol() {
        let (_dir, ws, base, _head) = fixture_with(false);
        let before = ws.change_impact("HEAD~1..HEAD").expect("impact before indexing");
        assert!(
            before
                .notes
                .iter()
                .any(|note| note.contains("dependents of base symbols were not read")
                    && note.contains("Workspace::index_revision")),
            "{:?}",
            before.notes
        );

        let report = ws.index_revision("HEAD~1").expect("index the base revision");
        assert!(report.stats.scanned >= 1, "the base commit's files are scanned");

        let after = ws.change_impact("HEAD~1..HEAD").expect("impact after indexing");
        assert!(
            after.notes.iter().all(|note| !note.contains("were not read")),
            "{:?}",
            after.notes
        );
        let gone = after
            .symbols
            .iter()
            .find(|symbol| symbol.name == "gone")
            .expect("gone is removed");
        let dependents = gone.dependents.as_ref().expect("the indexed base answers");
        assert_eq!(
            (dependents.side.as_str(), dependents.revision.as_str()),
            ("base", base.as_str())
        );
        assert_eq!(
            dependents.callers,
            [
                DependentCaller {
                    path: RelPath::from("src/b.rs"),
                    line: 2
                },
                DependentCaller {
                    path: RelPath::from("src/b_tests.rs"),
                    line: 2
                },
            ]
        );
    }

    #[test]
    fn indexing_a_revision_that_does_not_resolve_is_an_invalid_argument() {
        let (_dir, ws, _base, _head) = fixture_with(false);
        let error = ws.index_revision("no-such-revision").expect_err("an unknown revision");
        assert!(
            matches!(&error, EngineError::InvalidArgument(message) if message.contains("no-such-revision")),
            "{error:?}"
        );
    }

    #[test]
    fn a_dirty_working_tree_changes_neither_the_dependents_nor_their_revision() {
        let (dir, ws, _base, _head) = fixture();
        let clean = ws.change_impact("HEAD~1..HEAD").expect("clean impact");
        // A caller shifted in the working tree: reading it live would move the caller's line or
        // fail the stale check, and reading the index again would change nothing.
        write(
            dir.path(),
            "src/b.rs",
            "// shifted\n\nuse crate::a::gone;\npub fn caller() { gone(); }\n",
        );
        let dirty = ws.change_impact("HEAD~1..HEAD").expect("dirty impact");
        assert_eq!(dirty.symbols, clean.symbols, "dependents and revisions are the index's");
        assert!(
            dirty.notes.iter().any(|note| note.contains("working tree is dirty")),
            "{:?}",
            dirty.notes
        );
    }

    /// A repo whose head commit changes `fanout` and whose head `src/callers.rs` calls it `calls`
    /// times: the head index is the only one a head-side symbol reads.
    fn fanout_fixture(calls: usize) -> (tempfile::TempDir, Workspace) {
        crate::store::init_isolated_cache();
        let dir = empty_repo();
        let root = dir.path();
        let body = "    fanout();\n".repeat(calls);
        commit(
            root,
            &[
                ("basemind.toml", b""),
                ("Cargo.toml", b"[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n"),
                ("src/lib.rs", b"mod a;\nmod callers;\n"),
                ("src/a.rs", b"pub fn fanout() -> u32 { 1 }\n"),
                ("src/callers.rs", b"pub fn run() {}\n"),
            ],
            "base",
        );
        write(root, "src/a.rs", "pub fn fanout() -> u32 { 2 }\n");
        write(root, "src/callers.rs", &format!("pub fn run() {{\n{body}}}\n"));
        commit(root, &[], "head");
        let ws = scanned_workspace(root, true);
        (dir, ws)
    }

    #[test]
    fn a_caller_list_past_its_cap_reports_the_cut() {
        let (_dir, ws) = fanout_fixture(250);
        let changes = ws.change_impact("HEAD~1..HEAD").expect("impact");
        let fanout = changes
            .symbols
            .iter()
            .find(|symbol| symbol.name == "fanout")
            .expect("fanout changed");
        let dependents = fanout.dependents.as_ref().expect("the head index answers");
        assert_eq!(dependents.side, "head");
        assert_eq!(dependents.callers.len(), 200, "{:?}", dependents.callers);
        assert!(dependents.truncated, "the caller list stopped at its cap");
    }

    /// A repo whose head `src/a.ts` calls `target` `calls` times through a local `target` binding
    /// before the one call that reaches the exported function. Every site shares the definition's
    /// content, so the name scan meets them in source order, with the caller last.
    #[cfg(feature = "code-intel-js")]
    fn shadowed_calls_fixture(calls: usize) -> (tempfile::TempDir, Workspace, u32) {
        crate::store::init_isolated_cache();
        let dir = empty_repo();
        let root = dir.path();
        let sites = "  target();\n".repeat(calls);
        commit(
            root,
            &[
                ("basemind.toml", b""),
                ("src/a.ts", b"export function target() { return 1; }\n"),
            ],
            "base",
        );
        write(
            root,
            "src/a.ts",
            &format!(
                "export function target() {{ return 2; }}\nexport function shadow() {{\n  const target = () => 3;\n{sites}}}\nexport function real() {{ target(); }}\n"
            ),
        );
        commit(root, &[], "head");
        let ws = scanned_workspace(root, true);
        let real_line = u32::try_from(calls).expect("calls fit in a line number") + 5;
        (dir, ws, real_line)
    }

    /// The first page of a name's call sites as `code impact` reads it: the definition pinned, no
    /// resolution filter, 201 rows.
    #[cfg(feature = "code-intel-js")]
    fn first_page(ws: &Workspace, path: &RelPath, name: &str, line: u32) -> FindCallersResponse {
        let store = ws.store_read();
        let index = index_for_refs(&store).expect("refs index");
        let cache = ws.cache.load_full();
        run_find_callers(
            &store,
            &*index,
            crate::engine::files::IndexedFiles::of(ws),
            &cache,
            FindCallersParams {
                path: path.clone(),
                name: name.to_string(),
                substring: false,
                kind: Some("function".to_string()),
                line: Some(line),
                limit: Some(201),
                max_tokens: None,
                cursor: None,
                resolution: None,
                scope: None,
            },
            || None,
        )
        .expect("callers")
    }

    #[cfg(feature = "code-intel-js")]
    #[test]
    fn a_caller_after_many_non_caller_sites_is_ranked_onto_the_first_page() {
        let calls = 250;
        let (_dir, ws, real_line) = shadowed_calls_fixture(calls);
        let path = RelPath::from("src/a.ts");
        let first = first_page(&ws, &path, "target", 1);
        assert_eq!(first.hits.len(), 201, "the first page is full");
        let grades: Vec<&str> = first.hits.iter().map(|hit| hit.resolution.as_str()).collect();
        assert!(
            first
                .hits
                .iter()
                .any(|hit| is_caller(hit.resolution) && hit.line == real_line),
            "the proven caller ranks onto the first page: {grades:?}"
        );
        assert!(first.next_cursor.is_some(), "the non-caller sites wait on later pages");
        let changes = ws.change_impact("HEAD~1..HEAD").expect("impact");
        let target = changes
            .symbols
            .iter()
            .find(|symbol| symbol.name == "target")
            .expect("target changed");
        let dependents = target.dependents.as_ref().expect("the head index answers");
        assert_eq!(
            dependents.callers,
            [DependentCaller {
                path: path.clone(),
                line: real_line
            }],
            "the caller after the non-caller page is still listed"
        );
        assert!(!dependents.truncated, "every call site was read");
    }
}
