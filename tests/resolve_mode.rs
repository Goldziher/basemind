//! A working-tree `scan` runs the cheapest resolve pass that leaves the index exactly as the
//! wholesale pass would: none when nothing changed, the scoped pass when only indexed files moved,
//! and the wholesale pass whenever that cannot be shown (a resolver-config file moved, the precision
//! setting flipped, the last pass's record is missing or a pass is owed, too many files moved).
//!
//! Each case scans a small repo, applies edits, rescans, and checks two things: the mode the rescan
//! reports, and that the persisted resolution rows equal those of a fresh scan of the final tree,
//! so a scoped or skipped pass is never compared with itself. A case that expects rows to move
//! asserts they did, so equality is never two unchanged indexes agreeing. Cases skip (rather than
//! fail) when a grammar cannot be fetched.
#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use basemind::config::ConfigV1;
use basemind::intel::resolve_state::{ResolveMode, WholesaleReason};
use basemind::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING};

type Rows = Vec<(&'static str, Vec<u8>, Vec<u8>)>;

enum Edit<'a> {
    Write(&'a str, &'a str),
    Remove(&'a str),
}

/// What happens to the index between the two scans, beyond the edits.
enum Hook {
    None,
    ForgetState,
    MarkOwed,
}

#[derive(PartialEq)]
enum RowsMove {
    Change,
    Same,
    Any,
}

struct Case<'a> {
    name: &'a str,
    files: &'a [(&'a str, &'a str)],
    edits: &'a [Edit<'a>],
    hook: Hook,
    precise_after: bool,
    expect: ResolveMode,
    rows: RowsMove,
}

fn config(precise: bool) -> ConfigV1 {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    cfg.code_search.embed = false;
    cfg.code_intel.precise_resolution = precise;
    cfg
}

/// `body` with a first line naming the case, so no two cases share a content-addressed blob (the
/// blob namespace is process-global). Config files stay as written: they take no comments.
fn stamped(case: &str, rel: &str, body: &str) -> String {
    match Path::new(rel).extension().and_then(|ext| ext.to_str()) {
        Some("ts") => format!("// resolve-mode {case}\n{body}"),
        Some("py") => format!("# resolve-mode {case}\n{body}"),
        _ => body.to_string(),
    }
}

fn write(root: &Path, case: &str, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, stamped(case, rel, body)).unwrap();
}

fn scan_working(root: &Path, store: &mut Store, precise: bool) -> ScanReport {
    scan(
        root,
        store,
        &config(precise),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap()
}

fn rows(store: &Store) -> Rows {
    store.index_db.as_ref().unwrap().resolution_rows().unwrap()
}

fn run(case: &Case<'_>, probe: &str) {
    basemind::store::init_isolated_cache();
    let mut files: BTreeMap<&str, &str> = case.files.iter().copied().collect();
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in &files {
        write(dir.path(), case.name, rel, body);
    }
    let mut store = Store::open(dir.path(), VIEW_WORKING).unwrap();
    let first = scan_working(dir.path(), &mut store, false);
    if store.lookup(probe).is_none() {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            &format!("the grammar for {probe} is unavailable"),
        );
        return;
    }
    assert_eq!(
        first.resolve_mode,
        Some(ResolveMode::Wholesale(WholesaleReason::FirstScan)),
        "{}: the first scan",
        case.name
    );
    let db = store.index_db.as_ref().unwrap();
    assert!(
        !db.resolve_dirty(),
        "{}: a completed pass leaves nothing owed",
        case.name
    );
    let before = rows(&store);

    let db = store.index_db.as_ref().unwrap();
    match case.hook {
        Hook::None => {}
        Hook::ForgetState => db.clear_resolve_state().unwrap(),
        Hook::MarkOwed => db.set_resolve_dirty(true).unwrap(),
    }
    for edit in case.edits {
        match edit {
            Edit::Write(rel, body) => {
                write(dir.path(), case.name, rel, body);
                files.insert(rel, body);
            }
            Edit::Remove(rel) => {
                fs::remove_file(dir.path().join(rel)).unwrap();
                files.remove(rel);
            }
        }
    }
    let second = scan_working(dir.path(), &mut store, case.precise_after);
    assert_eq!(
        second.resolve_mode,
        Some(case.expect),
        "{}: the rescan's mode",
        case.name
    );
    assert!(
        !store.index_db.as_ref().unwrap().resolve_dirty(),
        "{}: a completed rescan leaves nothing owed",
        case.name
    );
    let after = rows(&store);

    let fresh_dir = tempfile::tempdir().unwrap();
    for (rel, body) in &files {
        write(fresh_dir.path(), case.name, rel, body);
    }
    let mut fresh_store = Store::open(fresh_dir.path(), VIEW_WORKING).unwrap();
    scan_working(fresh_dir.path(), &mut fresh_store, case.precise_after);
    assert!(
        after == rows(&fresh_store),
        "{}: the rescan's rows diverged from a fresh scan of the final tree",
        case.name
    );
    match case.rows {
        RowsMove::Change => assert_ne!(before, after, "{}: the edits must move the rows", case.name),
        RowsMove::Same => assert_eq!(before, after, "{}: nothing may move the rows", case.name),
        RowsMove::Any => {}
    }
}

fn with<'a>(fixture: &[(&'a str, &'a str)], filler: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    fixture.iter().chain(filler).copied().collect()
}

const SCOPED: ResolveMode = ResolveMode::Incremental;
const CONFIG_CHANGED: ResolveMode = ResolveMode::Wholesale(WholesaleReason::ConfigChanged);

#[cfg(feature = "code-intel-js")]
#[test]
fn typescript_modes() {
    const FILLER: &[(&str, &str)] = &[
        ("f0.ts", "export const f0 = 0;\n"),
        ("f1.ts", "export const f1 = 1;\n"),
        ("f2.ts", "export const f2 = 2;\n"),
        ("f3.ts", "export const f3 = 3;\n"),
        ("f4.ts", "export const f4 = 4;\n"),
        ("f5.ts", "export const f5 = 5;\n"),
        ("f6.ts", "export const f6 = 6;\n"),
        ("f7.ts", "export const f7 = 7;\n"),
    ];
    const HELPER: &str = "export function helper() {\n  return 1;\n}\n";
    const HELPER_MOVED: &str = "const pad = 0;\nexport function helper() {\n  return pad + 1;\n}\n";
    const BARREL: &str = "import { helper } from './impl';\nexport { helper };\n";
    const APP: &str = "import { helper } from './index';\nexport const run = () => helper();\n";
    const THING: &str = "export const thing = 1;\n";
    const USES_ALIAS: &str = "import { thing } from '@lib/thing';\nexport const v = thing;\n";
    const TSCONFIG_LIB: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
    const UTIL: &str = "export const value = 1;\n";
    const USES_UTIL: &str = "import { value } from './util';\nexport const v = value;\n";

    let barrel = with(&[("impl.ts", HELPER), ("index.ts", BARREL), ("app.ts", APP)], FILLER);
    let barrel_with_manifest = with(
        &[
            ("impl.ts", HELPER),
            ("index.ts", BARREL),
            ("app.ts", APP),
            ("package.json", r#"{"name":"a"}"#),
        ],
        FILLER,
    );
    let aliased = with(&[("lib/thing.ts", THING), ("src/app.ts", USES_ALIAS)], FILLER);
    let util = with(
        &[("util.ts", UTIL), ("app.ts", USES_UTIL), ("other.ts", USES_UTIL)],
        FILLER,
    );

    let cases = [
        Case {
            name: "ts-no-change",
            files: &barrel,
            edits: &[],
            hook: Hook::None,
            precise_after: false,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "ts-indexed-edit",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::None,
            precise_after: false,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-too-many-changes",
            files: &barrel,
            edits: &[
                Edit::Write("impl.ts", HELPER_MOVED),
                Edit::Write("f0.ts", "export const f0 = 10;\n"),
                Edit::Write("f1.ts", "export const f1 = 11;\n"),
            ],
            hook: Hook::None,
            precise_after: false,
            expect: ResolveMode::Wholesale(WholesaleReason::TooManyChanges),
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-removed-importer",
            files: &util,
            edits: &[Edit::Remove("app.ts")],
            hook: Hook::None,
            precise_after: false,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-tsconfig-added",
            files: &aliased,
            edits: &[Edit::Write("tsconfig.json", TSCONFIG_LIB)],
            hook: Hook::None,
            precise_after: false,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-manifest-touched",
            files: &barrel_with_manifest,
            edits: &[Edit::Write("package.json", r#"{"name":"ab"}"#)],
            hook: Hook::None,
            precise_after: false,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Any,
        },
        Case {
            name: "ts-manifest-touched-with-an-indexed-edit",
            files: &barrel_with_manifest,
            edits: &[
                Edit::Write("package.json", r#"{"name":"ab"}"#),
                Edit::Write("impl.ts", HELPER_MOVED),
            ],
            hook: Hook::None,
            precise_after: false,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-precise-flip",
            files: &barrel,
            edits: &[],
            hook: Hook::None,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::PreciseChanged),
            rows: RowsMove::Any,
        },
        Case {
            name: "ts-missing-state",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::ForgetState,
            precise_after: false,
            expect: ResolveMode::Wholesale(WholesaleReason::NoState),
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-owed-pass",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::MarkOwed,
            precise_after: false,
            expect: ResolveMode::Wholesale(WholesaleReason::Interrupted),
            rows: RowsMove::Change,
        },
    ];
    for case in &cases {
        run(case, "impl.ts");
    }
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn python_modes() {
    const FILLER: &[(&str, &str)] = &[
        ("f0.py", "F0 = 0\n"),
        ("f1.py", "F1 = 1\n"),
        ("f2.py", "F2 = 2\n"),
        ("f3.py", "F3 = 3\n"),
        ("f4.py", "F4 = 4\n"),
        ("f5.py", "F5 = 5\n"),
        ("f6.py", "F6 = 6\n"),
        ("f7.py", "F7 = 7\n"),
    ];
    const IMPL: &str = "def foo():\n    return 1\n";
    const IMPL_MOVED: &str = "PAD = 0\n\n\ndef foo():\n    return PAD + 1\n";
    const INIT: &str = "from pkg.impl import foo\n";
    const APP: &str = "from pkg import foo\n\n\ndef run():\n    return foo()\n";

    let package = with(
        &[("pkg/impl.py", IMPL), ("pkg/__init__.py", INIT), ("app.py", APP)],
        FILLER,
    );

    let cases = [
        Case {
            name: "py-no-change",
            files: &package,
            edits: &[],
            hook: Hook::None,
            precise_after: false,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "py-indexed-edit",
            files: &package,
            edits: &[Edit::Write("pkg/impl.py", IMPL_MOVED)],
            hook: Hook::None,
            precise_after: false,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "py-removed-importer",
            files: &package,
            edits: &[Edit::Remove("app.py")],
            hook: Hook::None,
            precise_after: false,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "py-manifest-added",
            files: &package,
            edits: &[Edit::Write("pyproject.toml", "[project]\nname = \"a\"\n")],
            hook: Hook::None,
            precise_after: false,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Any,
        },
        Case {
            name: "py-precise-flip",
            files: &package,
            edits: &[],
            hook: Hook::None,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::PreciseChanged),
            rows: RowsMove::Any,
        },
        Case {
            name: "py-missing-state",
            files: &package,
            edits: &[Edit::Write("pkg/impl.py", IMPL_MOVED)],
            hook: Hook::ForgetState,
            precise_after: false,
            expect: ResolveMode::Wholesale(WholesaleReason::NoState),
            rows: RowsMove::Change,
        },
    ];
    for case in &cases {
        run(case, "pkg/impl.py");
    }
}
