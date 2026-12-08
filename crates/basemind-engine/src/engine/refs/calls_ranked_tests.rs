//! Pinned callers are collected, filtered by language family and `resolution`, ranked and paged by
//! offset: a page is a prefix of a longer one, a filter never leaves an empty page, `total` does not
//! move from page to page, and a call in a language that cannot call the definition is no caller.

use super::tests::{local_index, scan_fixture};
use crate::engine::cursor::Cursor;
#[cfg(feature = "code-intel-stack")]
use crate::engine::types::refs::Resolution;
use crate::engine::types::refs::{FindCallersParams, FindCallersResponse, ResolutionFilter};
use crate::path::RelPath;

fn write(root: &std::path::Path, name: &str, text: &str) {
    if let Some(parent) = std::path::Path::new(name).parent() {
        std::fs::create_dir_all(root.join(parent)).expect("parent dir");
    }
    std::fs::write(root.join(name), text).expect("write fixture file");
}

/// A scanned repository for `files`, whose pinned callers of `name` at `def` are asked for page by
/// page.
struct Fixture {
    _dir: tempfile::TempDir,
    store: crate::store::Store,
    cache: crate::engine::MapCache,
    root: std::path::PathBuf,
}

impl Fixture {
    fn new(files: &[(String, String)]) -> Self {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        for (name, text) in files {
            write(&root, name, text);
        }
        let (store, cache) = scan_fixture(&root);
        Self {
            _dir: dir,
            store,
            cache,
            root,
        }
    }

    fn callers(
        &self,
        def: &str,
        name: &str,
        limit: u32,
        cursor: Option<Cursor>,
        filter: Option<&str>,
    ) -> FindCallersResponse {
        super::run_find_callers(
            &self.store,
            &local_index(&self.store),
            crate::engine::files::IndexedFiles::contained(&self.root),
            &self.cache,
            FindCallersParams {
                substring: false,
                path: RelPath::from(def),
                name: name.to_string(),
                kind: None,
                line: Some(1),
                limit: Some(limit),
                max_tokens: None,
                cursor,
                resolution: filter.map(|raw| ResolutionFilter::parse(raw).expect("a valid filter")),
                scope: None,
            },
            || None,
        )
        .expect("find_callers")
    }

    /// Every page from the first, as `(path, line)` rows and the `total` each page reported.
    fn walk(&self, def: &str, name: &str, limit: u32, filter: Option<&str>) -> (Vec<(String, u32)>, Vec<u32>) {
        let (mut rows, mut totals, mut cursor) = (Vec::new(), Vec::new(), None);
        loop {
            let page = self.callers(def, name, limit, cursor, filter);
            totals.push(page.total);
            rows.extend(page.hits.iter().map(|hit| (hit.path.to_string(), hit.line)));
            if page.next_cursor.is_none() {
                break;
            }
            assert!(!page.hits.is_empty(), "a page with a cursor is not empty");
            cursor = page.next_cursor;
        }
        (rows, totals)
    }
}

fn files(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(name, text)| ((*name).to_string(), (*text).to_string()))
        .collect()
}

/// A definition `entries` called from its own file, and `copies` files that call a method of the
/// same name on something else.
fn entries_fixture(copies: usize) -> Fixture {
    let mut all = files(&[(
        "a.py",
        "def entries():\n    return []\n\ndef use():\n    return entries()\n",
    )]);
    all.extend((1..=copies).map(|i| (format!("m{i}.py"), format!("def f{i}(o):\n    return o.entries()\n"))));
    Fixture::new(&all)
}

/// The proven/filtered provenance these page over is produced by the stack-graph engine, which
/// the default-feature engine test build compiles out.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_resolution_filter_fills_the_first_page_and_totals_the_filtered_rows() {
    let fixture = entries_fixture(300);

    let first = fixture.callers("a.py", "entries", 20, None, Some("same_file"));
    let rows: Vec<(String, u32)> = first.hits.iter().map(|hit| (hit.path.to_string(), hit.line)).collect();
    assert_eq!(
        rows,
        [("a.py".to_string(), 5)],
        "the proven caller is on the first page"
    );
    assert_eq!(first.total, 1, "total counts the rows the filter admits");
    assert!(first.next_cursor.is_none(), "nothing remains past the one admitted row");

    let (walked, totals) = fixture.walk("a.py", "entries", 20, Some("same_file"));
    assert_eq!(walked, rows);
    assert!(totals.iter().all(|total| *total == 1), "{totals:?}");
}

/// The proven/filtered provenance these page over is produced by the stack-graph engine, which
/// the default-feature engine test build compiles out.
#[cfg(feature = "code-intel-stack")]
#[test]
fn walking_every_page_with_a_filter_matches_filtering_the_unpaged_list() {
    let fixture = entries_fixture(30);
    let all = fixture.callers("a.py", "entries", 500, None, None);
    let admits = |resolution: Resolution| matches!(resolution, Resolution::NameOnly | Resolution::NameUnique);
    let mut expected: Vec<(String, u32)> = all
        .hits
        .iter()
        .filter(|hit| admits(hit.resolution))
        .map(|hit| (hit.path.to_string(), hit.line))
        .collect();
    expected.sort();

    let (mut walked, totals) = fixture.walk("a.py", "entries", 7, Some("name_only,name_unique"));
    walked.sort();
    assert_eq!(walked, expected);
    assert_eq!(expected.len(), 30);
    assert!(totals.iter().all(|total| *total == 30), "{totals:?}");
}

/// The proven/filtered provenance these page over is produced by the stack-graph engine, which
/// the default-feature engine test build compiles out.
#[cfg(feature = "code-intel-stack")]
#[test]
fn the_first_page_is_a_prefix_of_a_longer_page() {
    let mut all = files(&[("z_def.py", "def ip(x):\n    return x\n\ndef use():\n    return ip(1)\n")]);
    for name in ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf"] {
        all.push((format!("{name}.py"), format!("def {name}(o):\n    return o.ip()\n")));
    }
    let fixture = Fixture::new(&all);
    let rows = |limit| -> Vec<(String, u32)> {
        fixture
            .callers("z_def.py", "ip", limit, None, None)
            .hits
            .iter()
            .map(|hit| (hit.path.to_string(), hit.line))
            .collect()
    };
    let (three, four, hundred) = (rows(3), rows(4), rows(100));
    assert_eq!(hundred.len(), 8);
    assert_eq!(three.len(), 3);
    for page in [&three, &four] {
        assert!(
            page.iter().all(|row| hundred.contains(row)),
            "{page:?} is a subset of {hundred:?}"
        );
    }
    assert!(
        three.iter().all(|row| four.contains(row)),
        "the page of three is inside the page of four: {three:?} / {four:?}"
    );
    assert!(
        three.contains(&("z_def.py".to_string(), 5)),
        "the proven caller is on a page of three: {three:?}"
    );
}

#[test]
fn total_is_the_same_on_every_page_and_every_row_is_listed_once() {
    let fixture = entries_fixture(25);
    let (rows, totals) = fixture.walk("a.py", "entries", 7, None);
    assert_eq!(rows.len(), 26);
    let mut unique = rows.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), rows.len(), "no row repeats across pages");
    assert!(
        totals.len() > 1 && totals.iter().all(|total| *total == 26),
        "{totals:?}"
    );
}

/// The proven/filtered provenance these page over is produced by the stack-graph engine, which
/// the default-feature engine test build compiles out.
#[cfg(feature = "code-intel-stack")]
#[test]
fn a_same_file_caller_ranks_ahead_of_name_only_rows() {
    let fixture = entries_fixture(40);
    let first = fixture.callers("a.py", "entries", 3, None, None);
    let top = &first.hits[0];
    assert_eq!((top.path.to_string(), top.line), ("a.py".to_string(), 5));
    assert_eq!(top.resolution, Resolution::SameFile);
}

#[test]
fn callers_total_counts_only_the_definitions_language_family() {
    let fixture = Fixture::new(&files(&[
        ("def.py", "def target():\n    return 1\n"),
        ("use.py", "import def_mod\n\ndef go():\n    return def_mod.target()\n"),
        ("other.js", "function go() {\n  return x.target();\n}\n"),
        ("other.rs", "fn go() {\n    x.target();\n}\n"),
    ]));
    let page = fixture.callers("def.py", "target", 20, None, None);
    let paths: Vec<String> = page.hits.iter().map(|hit| hit.path.to_string()).collect();
    assert_eq!(paths, ["use.py"], "only the Python call counts: {paths:?}");
    assert_eq!(page.total, 1);
}

#[test]
fn a_javascript_definition_still_sees_typescript_callers() {
    let fixture = Fixture::new(&files(&[
        ("def.js", "export function target() {\n  return 1;\n}\n"),
        (
            "use.ts",
            "import { target } from './def';\n\nexport function go() {\n  return target();\n}\n",
        ),
        ("other.py", "def go():\n    return x.target()\n"),
    ]));
    let page = fixture.callers("def.js", "target", 20, None, None);
    let paths: Vec<String> = page.hits.iter().map(|hit| hit.path.to_string()).collect();
    assert_eq!(paths, ["use.ts"], "{paths:?}");
    assert_eq!(page.total, 1);
}

#[test]
fn a_cursor_that_is_not_an_offset_is_refused() {
    let fixture = entries_fixture(3);
    let forged = Cursor::encode_fjall(&[1, 2, 3]);
    let result = super::run_find_callers(
        &fixture.store,
        &local_index(&fixture.store),
        crate::engine::files::IndexedFiles::contained(&fixture.root),
        &fixture.cache,
        FindCallersParams {
            substring: false,
            path: RelPath::from("a.py"),
            name: "entries".to_string(),
            kind: None,
            line: Some(1),
            limit: Some(1),
            max_tokens: None,
            cursor: Some(forged),
            resolution: None,
            scope: None,
        },
        || None,
    );
    assert!(
        result.is_err(),
        "a cursor that carries no generation and offset is stale"
    );
}

/// A base defined nowhere in the index with no subtype spelling its name answers empty with a note
/// that the match is textual; a base that has subtypes, or is defined in the index, carries none.
#[test]
fn an_external_base_with_no_implementations_carries_the_textual_name_note() {
    use crate::engine::refs::impls::run_find_implementations;
    use crate::engine::types::refs::FindImplementationsParams;

    let fixture = Fixture::new(&files(&[
        ("child.py", "class Child(LibBase):\n    pass\n"),
        ("own.py", "class Own:\n    pass\n"),
    ]));
    let notes = |base: &str| {
        run_find_implementations(
            &local_index(&fixture.store),
            FindImplementationsParams {
                trait_name: base.to_string(),
                substring: false,
                language: None,
                limit: None,
                max_tokens: None,
                cursor: None,
            },
            None,
            &fixture.cache,
            &crate::engine::tokens::BytesPerFour,
            || None,
        )
        .expect("implementations")
        .notes
    };
    let external = notes("NoSuchLibraryBase");
    assert_eq!(external.len(), 1, "{external:?}");
    assert!(external[0].contains("matched by its textual name"), "{external:?}");
    assert!(
        notes("LibBase").is_empty(),
        "a base with a subtype has rows, so no note"
    );
    assert!(notes("Own").is_empty(), "a base the index defines carries no note");
}
