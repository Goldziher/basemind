//! A working-tree `scan` runs the cheapest resolve pass that leaves the index exactly as the
//! wholesale pass would: none when nothing changed, the scoped pass when only indexed files moved,
//! and the wholesale pass whenever that cannot be shown (a file a resolver read moved, whatever it is
//! called or wherever it lives, the precision setting flipped, the last pass's record is missing or a
//! pass is owed, too many files moved).
//!
//! Each case scans a small repo, applies edits, rescans, and checks two things: the mode the rescan
//! reports, and that the persisted resolution rows equal those of a fresh scan of the final tree,
//! so a scoped or skipped pass is never compared with itself. Both scans run with
//! `precise_resolution` on, except in the cases that flip it: only the precise engines record the
//! imports, probes and inputs whose change these cases exercise, so a locals-only index has none
//! to move. A case that expects rows to move
//! asserts they did, so equality is never two unchanged indexes agreeing. Cases skip (rather than
//! fail) when a grammar cannot be fetched.
#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use basemind::config::ConfigV1;
use basemind::intel::resolve_state::{ResolveMode, WholesaleReason};
#[cfg(feature = "code-intel-js")]
use basemind::scanner::scan_paths;
use basemind::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING};

type Rows = Vec<(&'static str, Vec<u8>, Vec<u8>)>;

enum Edit<'a> {
    Write(&'a str, &'a str),
    /// A write of the same length that puts the modification time back.
    #[cfg(feature = "code-intel-js")]
    WriteKeepingMtime(&'a str, &'a str),
    Remove(&'a str),
}

/// What happens to the index between the two scans, beyond the edits.
enum Hook {
    None,
    ForgetState,
    #[cfg(feature = "code-intel-js")]
    MarkOwed,
    #[cfg(feature = "code-intel-js")]
    OverflowInputs,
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
    /// The precision setting of the first scan.
    precise_before: bool,
    /// The precision setting of the rescan, and of the fresh scan the rows are compared with.
    precise_after: bool,
    expect: ResolveMode,
    rows: RowsMove,
}

/// The resolver's input recording is process-wide, so two scans resolving at once record each
/// other's reads. The tests of this file take turns.
fn one_resolve_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
    let first = scan_working(dir.path(), &mut store, case.precise_before);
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
        #[cfg(feature = "code-intel-js")]
        Hook::MarkOwed => db.set_resolve_dirty(true).unwrap(),
        #[cfg(feature = "code-intel-js")]
        Hook::OverflowInputs => basemind::intel::resolve_state::mark_inputs_unbounded(db),
    }
    for edit in case.edits {
        match edit {
            Edit::Write(rel, body) => {
                write(dir.path(), case.name, rel, body);
                files.insert(rel, body);
            }
            #[cfg(feature = "code-intel-js")]
            Edit::WriteKeepingMtime(rel, body) => {
                let path = dir.path().join(rel);
                let (len, mtime) = {
                    let meta = fs::metadata(&path).unwrap();
                    (meta.len(), meta.modified().unwrap())
                };
                assert_eq!(len, body.len() as u64, "{}: the edit must keep the size", case.name);
                write(dir.path(), case.name, rel, body);
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(mtime)
                    .unwrap();
                assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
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
const INPUTS_CHANGED: ResolveMode = ResolveMode::Wholesale(WholesaleReason::InputsChanged);

#[cfg(feature = "code-intel-js")]
#[test]
fn typescript_modes() {
    let _serial = one_resolve_at_a_time();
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

    // A tsconfig that takes its `paths` from a sibling whose name no resolver-config rule matches.
    const SHARED_PATHS: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
    const SHARED_PATHS_ELSEWHERE: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lix/*"]}}}"#;
    const EXTENDS_SHARED: &str = r#"{"extends":"./shared.paths.json"}"#;
    let extending = with(
        &[
            ("lib/thing.ts", THING),
            ("src/app.ts", USES_ALIAS),
            ("tsconfig.json", EXTENDS_SHARED),
            ("shared.paths.json", SHARED_PATHS),
        ],
        FILLER,
    );

    // A manifest the scan never sees (ignored), that `#util` is mapped through.
    const IGNORED_MANIFEST: &str = r##"{"name":"@acme/ui","imports":{"#util":"./src/util.ts"}}"##;
    const IGNORED_MANIFEST_OTHER: &str = r##"{"name":"@acme/ui","imports":{"#util":"./src/oth.ts"}}"##;
    const USES_HASH_IMPORT: &str = "import { value } from '#util';\nexport const v = value;\n";
    let hidden_manifest = with(
        &[
            (".ignore", "packages/ui/package.json\n"),
            ("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n"),
            ("package.json", r#"{"name":"root"}"#),
            ("packages/ui/package.json", IGNORED_MANIFEST),
            ("packages/ui/src/util.ts", UTIL),
            ("packages/ui/src/oth.ts", "export const value = 2;\n"),
            ("packages/ui/src/index.ts", USES_HASH_IMPORT),
        ],
        FILLER,
    );

    // `./gen` resolves to `gen.js`; an ignored `gen.ts` would shadow it. The scan never indexes it,
    // but the resolver probes for it.
    let shadowed = with(
        &[
            (".ignore", "gen.ts\n"),
            ("gen.js", "export const value = 1;\n"),
            ("app.ts", "import { value } from './gen';\nexport const v = value;\n"),
        ],
        FILLER,
    );
    let shadowing = with(
        &[
            (".ignore", "gen.ts\n"),
            ("gen.ts", "export const value = 1;\n"),
            ("gen.js", "export const value = 1;\n"),
            ("app.ts", "import { value } from './gen';\nexport const v = value;\n"),
        ],
        FILLER,
    );

    let cases = [
        Case {
            name: "ts-no-change",
            files: &barrel,
            edits: &[],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "ts-indexed-edit",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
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
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::TooManyChanges),
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-removed-importer",
            files: &util,
            edits: &[Edit::Remove("app.ts")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-tsconfig-added",
            files: &aliased,
            edits: &[Edit::Write("tsconfig.json", TSCONFIG_LIB)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-manifest-touched",
            files: &barrel_with_manifest,
            edits: &[Edit::Write("package.json", r#"{"name":"ab"}"#)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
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
            precise_before: true,
            precise_after: true,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-extends-target-unchanged",
            files: &extending,
            edits: &[],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "ts-extends-target-edited",
            files: &extending,
            edits: &[Edit::Write("shared.paths.json", SHARED_PATHS_ELSEWHERE)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-extends-target-edited-keeping-size-and-mtime",
            files: &extending,
            edits: &[Edit::WriteKeepingMtime("shared.paths.json", SHARED_PATHS_ELSEWHERE)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-extends-target-edited-with-an-indexed-edit",
            files: &extending,
            edits: &[
                Edit::Write("shared.paths.json", SHARED_PATHS_ELSEWHERE),
                Edit::Write("lib/thing.ts", "export const thing = 2;\n"),
            ],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-ignored-manifest-unchanged",
            files: &hidden_manifest,
            edits: &[],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "ts-ignored-manifest-edited",
            files: &hidden_manifest,
            edits: &[Edit::Write("packages/ui/package.json", IGNORED_MANIFEST_OTHER)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-ignored-file-appears-in-a-probed-place",
            files: &shadowed,
            edits: &[Edit::Write("gen.ts", "export const value = 3;\n")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Any,
        },
        Case {
            name: "ts-ignored-file-vanishes-from-a-probed-place",
            files: &shadowing,
            edits: &[Edit::Remove("gen.ts")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: INPUTS_CHANGED,
            rows: RowsMove::Any,
        },
        Case {
            name: "ts-ignore-file-edited",
            files: &shadowed,
            edits: &[Edit::Write(".ignore", "other.ts\n")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Any,
        },
        Case {
            name: "ts-inputs-overflowed",
            files: &barrel,
            edits: &[],
            hook: Hook::OverflowInputs,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::InputsUnbounded),
            rows: RowsMove::Same,
        },
        Case {
            name: "ts-precise-flip",
            files: &barrel,
            edits: &[],
            hook: Hook::None,
            precise_before: false,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::PreciseChanged),
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-missing-state",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::ForgetState,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::NoState),
            rows: RowsMove::Change,
        },
        Case {
            name: "ts-owed-pass",
            files: &barrel,
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            hook: Hook::MarkOwed,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::Interrupted),
            rows: RowsMove::Change,
        },
    ];
    for case in &cases {
        run(case, "f0.ts");
    }
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn python_modes() {
    let _serial = one_resolve_at_a_time();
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
    // A project below the repo root, whose source root lists `pkg` and nothing the index holds
    // beside it; `vendored/` is ignored, so it appears in the project's listing without ever being
    // indexed. (A project at the repo root adds no listing: its roots are always searched, and the
    // probes of the importers cover what appears in them.)
    let project = with(
        &[
            (".ignore", "vendored/\n"),
            ("svc/pyproject.toml", "[project]\nname = \"a\"\n"),
            ("svc/pkg/impl.py", IMPL),
            ("svc/pkg/__init__.py", INIT),
            ("svc/app.py", APP),
        ],
        FILLER,
    );

    let cases = [
        Case {
            name: "py-no-change",
            files: &package,
            edits: &[],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "py-indexed-edit",
            files: &package,
            edits: &[Edit::Write("pkg/impl.py", IMPL_MOVED)],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "py-removed-importer",
            files: &package,
            edits: &[Edit::Remove("app.py")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: SCOPED,
            rows: RowsMove::Change,
        },
        Case {
            name: "py-manifest-added",
            files: &package,
            edits: &[Edit::Write("pyproject.toml", "[project]\nname = \"a\"\n")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: CONFIG_CHANGED,
            rows: RowsMove::Any,
        },
        Case {
            name: "py-unindexed-package-dir-appears",
            files: &project,
            edits: &[Edit::Write("svc/vendored/m.py", "X = 1\n")],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Any,
        },
        Case {
            name: "py-project-no-change",
            files: &project,
            edits: &[],
            hook: Hook::None,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
        Case {
            name: "py-precise-flip",
            files: &package,
            edits: &[],
            hook: Hook::None,
            precise_before: false,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::PreciseChanged),
            rows: RowsMove::Change,
        },
        Case {
            name: "py-missing-state",
            files: &package,
            edits: &[Edit::Write("pkg/impl.py", IMPL_MOVED)],
            hook: Hook::ForgetState,
            precise_before: true,
            precise_after: true,
            expect: ResolveMode::Wholesale(WholesaleReason::NoState),
            rows: RowsMove::Change,
        },
    ];
    for case in &cases {
        run(case, "f0.py");
    }
}

/// A watcher batch that edits an input a resolver recorded as a probe of the importers keeps the
/// next scan on the skip path; an edit it cannot account for leaves the next scan wholesale.
#[cfg(feature = "code-intel-js")]
#[test]
fn watcher_passes_keep_the_recorded_state_in_step() {
    let _serial = one_resolve_at_a_time();
    const THING: &str = "export const thing = 1;\n";
    const USES_ALIAS: &str = "import { thing } from '@lib/thing';\nexport const v = thing;\n";
    const SHARED_PATHS: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
    const SHARED_PATHS_ELSEWHERE: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lix/*"]}}}"#;
    const FILES: &[(&str, &str)] = &[
        (".ignore", "other.ts\n"),
        ("lib/thing.ts", THING),
        ("src/app.ts", USES_ALIAS),
        ("tsconfig.json", r#"{"extends":"./shared.paths.json"}"#),
        ("shared.paths.json", SHARED_PATHS),
    ];
    struct Watched<'a> {
        name: &'a str,
        edit: (&'a str, &'a str),
        expect: ResolveMode,
        rows: RowsMove,
    }
    let cases = [
        Watched {
            name: "watch-probed-extends-target",
            edit: ("shared.paths.json", SHARED_PATHS_ELSEWHERE),
            expect: ResolveMode::Skipped,
            rows: RowsMove::Change,
        },
        Watched {
            name: "watch-ignore-file",
            edit: (".ignore", "another.ts\n"),
            expect: ResolveMode::Skipped,
            rows: RowsMove::Same,
        },
    ];
    for case in cases {
        basemind::store::init_isolated_cache();
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in FILES {
            write(dir.path(), case.name, rel, body);
        }
        let mut store = Store::open(dir.path(), VIEW_WORKING).unwrap();
        scan_working(dir.path(), &mut store, true);
        if store.lookup("src/app.ts").is_none() {
            basemind::testing::unavailable(
                "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
                "the grammar for src/app.ts is unavailable",
            );
            return;
        }
        let before = rows(&store);
        let (rel, body) = case.edit;
        write(dir.path(), case.name, rel, body);
        scan_paths(
            dir.path(),
            &mut store,
            &config(true),
            &[dir.path().join(rel)],
            EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
        let second = scan_working(dir.path(), &mut store, true);
        assert_eq!(
            second.resolve_mode,
            Some(case.expect),
            "{}: the rescan's mode",
            case.name
        );

        let fresh_dir = tempfile::tempdir().unwrap();
        for (path, content) in FILES {
            let content = if *path == rel { body } else { content };
            write(fresh_dir.path(), case.name, path, content);
        }
        let mut fresh_store = Store::open(fresh_dir.path(), VIEW_WORKING).unwrap();
        scan_working(fresh_dir.path(), &mut fresh_store, true);
        let after = rows(&store);
        assert!(
            after == rows(&fresh_store),
            "{}: the rows diverged from a fresh scan of the final tree",
            case.name
        );
        match case.rows {
            RowsMove::Change => assert_ne!(before, after, "{}: the edit must move the rows", case.name),
            RowsMove::Same => assert_eq!(before, after, "{}: nothing may move the rows", case.name),
            RowsMove::Any => {}
        }
    }
}
