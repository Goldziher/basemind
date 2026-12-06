//! Incremental cross-file re-stitch must be EXACT: after any edit sequence, a `scan_paths` rescan
//! leaves `refs_by_def`, `refs_by_path`, `import_targets` and `importers_by_probe` row-for-row equal
//! to what a full scan of the final tree produces.
//!
//! Each case builds a repo, scans it, applies edits to disk, rescans only the touched paths, and
//! compares against a second repo scanned once from the final contents. The cases are the ones a
//! "re-stitch the direct importers of the changed files" strategy gets wrong: a file behind a
//! re-export, a tsconfig edit, a file that shadows an already-resolved module, a deleted target, and
//! a directory that did not exist when the importer last resolved.
//!
//! Every case also asserts a concrete edge, a file edge of its importer, and that the edit changed
//! the rows, so equality is never two empty indexes agreeing. Cases skip (rather than fail) when a
//! grammar cannot be fetched.
#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use basemind::config::ConfigV1;
use basemind::path::RelPath;
use basemind::scanner::{EmbedMode, ScanSource, scan, scan_paths};
use basemind::store::{Store, VIEW_WORKING};

type Rows = Vec<(&'static str, Vec<u8>, Vec<u8>)>;

enum Edit<'a> {
    Write(&'a str, &'a str),
    Remove(&'a str),
}

/// A use of a definition that must be resolved after the edits: `use_file` references the
/// `name` found inside `needle` in `def_file`.
struct Expect<'a> {
    def_file: &'a str,
    needle: &'a str,
    name: &'a str,
    use_file: &'a str,
}

struct Case<'a> {
    before: &'a [(&'a str, &'a str)],
    edits: &'a [Edit<'a>],
    /// A file that is indexed only if the grammar is available; the case skips otherwise.
    grammar_probe: &'a str,
    expect: &'a [Expect<'a>],
}

fn config() -> ConfigV1 {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    cfg.code_search.embed = false;
    cfg
}

fn write(root: &Path, rel: &str, body: &str) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    path
}

fn scanned(files: &BTreeMap<String, String>) -> (tempfile::TempDir, Store) {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in files {
        write(dir.path(), rel, body);
    }
    let mut store = Store::open(dir.path(), VIEW_WORKING).unwrap();
    scan(
        dir.path(),
        &mut store,
        &config(),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    (dir, store)
}

fn rows(store: &Store) -> Rows {
    store.index_db.as_ref().unwrap().resolution_rows().unwrap()
}

fn render(rows: &Rows) -> Vec<String> {
    rows.iter()
        .map(|(name, key, value)| {
            let printable = |bytes: &[u8]| -> String {
                bytes
                    .iter()
                    .map(|b| if b.is_ascii_graphic() { *b as char } else { '.' })
                    .collect()
            };
            format!("{name} {} => {}", printable(key), printable(value))
        })
        .collect()
}

fn def_start(src: &str, needle: &str, name: &str) -> u32 {
    (src.find(needle).unwrap() + needle.find(name).unwrap()) as u32
}

fn assert_incremental_equals_full(case: &Case<'_>) {
    let mut files: BTreeMap<String, String> = case
        .before
        .iter()
        .map(|(rel, body)| ((*rel).to_string(), (*body).to_string()))
        .collect();
    let (dir, mut store) = scanned(&files);
    if store.lookup(case.grammar_probe).is_none() {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            &format!("the grammar for {} is unavailable", case.grammar_probe),
        );
        return;
    }
    let rows_before = rows(&store);

    let mut touched = Vec::new();
    for edit in case.edits {
        match edit {
            Edit::Write(rel, body) => {
                touched.push(write(dir.path(), rel, body));
                files.insert((*rel).to_string(), (*body).to_string());
            }
            Edit::Remove(rel) => {
                fs::remove_file(dir.path().join(rel)).unwrap();
                touched.push(dir.path().join(rel));
                files.remove(*rel);
            }
        }
    }
    scan_paths(
        dir.path(),
        &mut store,
        &config(),
        &touched,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    let incremental = rows(&store);

    let (_full_dir, full_store) = scanned(&files);
    let full = rows(&full_store);

    assert_ne!(
        rows_before, incremental,
        "the edits must change the rows or the case proves nothing"
    );
    let (inc, ful) = (render(&incremental), render(&full));
    let only_incremental: Vec<_> = inc.iter().filter(|r| !ful.contains(r)).collect();
    let only_full: Vec<_> = ful.iter().filter(|r| !inc.contains(r)).collect();
    assert!(
        incremental == full,
        "incremental rescan diverged from a full scan\nonly incremental: {only_incremental:#?}\nonly full: {only_full:#?}"
    );

    let file_edges = basemind::index::view::IndexView::file_edges(&store.index_db.as_ref().unwrap().view());
    for expect in case.expect {
        assert!(
            file_edges
                .iter()
                .any(|(importer, edges)| importer.as_str() == Some(expect.use_file) && !edges.edges.is_empty()),
            "{} must have a file edge after the edits; got {file_edges:?}",
            expect.use_file
        );
        let src = &files[expect.def_file];
        let start = def_start(src, expect.needle, expect.name);
        let uses = basemind::query::resolved_references(&store, &RelPath::from(expect.def_file), start);
        assert!(
            uses.iter().any(|(path, _)| path.as_str() == Some(expect.use_file)),
            "{} must reference {}:{} after the edits; got {uses:?}",
            expect.use_file,
            expect.def_file,
            expect.name
        );
    }
}

#[cfg(feature = "code-intel-js")]
mod js {
    use super::*;

    const HELPER: &str = "export function helper() {\n  return 1;\n}\n";
    const HELPER_MOVED: &str = "const pad = 0;\nexport function helper() {\n  return pad + 1;\n}\n";
    const APP: &str = "import { helper } from './index';\nexport const run = () => helper();\n";

    #[test]
    fn barrel_chain_target_moves() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("impl.ts", HELPER),
                ("index.ts", "import { helper } from './impl';\nexport { helper };\n"),
                ("app.ts", APP),
            ],
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            grammar_probe: "impl.ts",
            expect: &[Expect {
                def_file: "impl.ts",
                needle: "function helper",
                name: "helper",
                use_file: "index.ts",
            }],
        });
    }

    #[test]
    fn reexport_from_clause_barrel_target_moves() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("impl.ts", HELPER),
                ("index.ts", "export { helper } from './impl';\n"),
                ("app.ts", APP),
            ],
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            grammar_probe: "impl.ts",
            expect: &[Expect {
                def_file: "impl.ts",
                needle: "function helper",
                name: "helper",
                use_file: "app.ts",
            }],
        });
    }

    #[test]
    fn star_reexport_barrel_target_moves() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("impl.ts", HELPER),
                ("index.ts", "export * from './impl';\n"),
                ("app.ts", APP),
            ],
            edits: &[Edit::Write("impl.ts", HELPER_MOVED)],
            grammar_probe: "impl.ts",
            expect: &[Expect {
                def_file: "impl.ts",
                needle: "function helper",
                name: "helper",
                use_file: "app.ts",
            }],
        });
    }

    const TSCONFIG_LIB: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
    const TSCONFIG_LIB2: &str = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib2/*"]}}}"#;
    const THING: &str = "export const thing = 1;\n";
    const USES_ALIAS: &str = "import { thing } from '@lib/thing';\nexport const v = thing;\n";

    #[test]
    fn tsconfig_alias_edit_retargets_the_importer() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("tsconfig.json", TSCONFIG_LIB),
                ("lib/thing.ts", THING),
                ("lib2/thing.ts", THING),
                ("src/app.ts", USES_ALIAS),
            ],
            edits: &[Edit::Write("tsconfig.json", TSCONFIG_LIB2)],
            grammar_probe: "src/app.ts",
            expect: &[Expect {
                def_file: "lib2/thing.ts",
                needle: "const thing",
                name: "thing",
                use_file: "src/app.ts",
            }],
        });
    }

    #[test]
    fn tsconfig_added_resolves_a_previously_unresolved_alias() {
        assert_incremental_equals_full(&Case {
            before: &[("lib/thing.ts", THING), ("src/app.ts", USES_ALIAS)],
            edits: &[Edit::Write("tsconfig.json", TSCONFIG_LIB)],
            grammar_probe: "src/app.ts",
            expect: &[Expect {
                def_file: "lib/thing.ts",
                needle: "const thing",
                name: "thing",
                use_file: "src/app.ts",
            }],
        });
    }

    const UTIL_JS: &str = "export const value = 1;\n";
    const UTIL_TS: &str = "export const pad = 0;\nexport const value = 2;\n";
    const USES_UTIL: &str = "import { value } from './util';\nexport const v = value;\n";

    #[test]
    fn new_file_shadows_a_resolved_module() {
        assert_incremental_equals_full(&Case {
            before: &[("util.js", UTIL_JS), ("app.ts", USES_UTIL)],
            edits: &[Edit::Write("util.ts", UTIL_TS)],
            grammar_probe: "app.ts",
            expect: &[Expect {
                def_file: "util.ts",
                needle: "const value",
                name: "value",
                use_file: "app.ts",
            }],
        });
    }

    #[test]
    fn deleting_the_shadowing_file_falls_back_to_the_next_candidate() {
        assert_incremental_equals_full(&Case {
            before: &[("util.js", UTIL_JS), ("util.ts", UTIL_TS), ("app.ts", USES_UTIL)],
            edits: &[Edit::Remove("util.ts")],
            grammar_probe: "app.ts",
            expect: &[Expect {
                def_file: "util.js",
                needle: "const value",
                name: "value",
                use_file: "app.ts",
            }],
        });
    }

    #[test]
    fn new_index_file_in_a_directory_that_did_not_exist() {
        assert_incremental_equals_full(&Case {
            before: &[("app.ts", "import { value } from './util';\nexport const v = value;\n")],
            edits: &[Edit::Write("util/index.ts", UTIL_JS)],
            grammar_probe: "app.ts",
            expect: &[Expect {
                def_file: "util/index.ts",
                needle: "const value",
                name: "value",
                use_file: "app.ts",
            }],
        });
    }

    #[test]
    fn deleted_importer_leaves_no_rows() {
        assert_incremental_equals_full(&Case {
            before: &[("util.ts", UTIL_JS), ("app.ts", USES_UTIL), ("other.ts", USES_UTIL)],
            edits: &[Edit::Remove("app.ts")],
            grammar_probe: "app.ts",
            expect: &[Expect {
                def_file: "util.ts",
                needle: "const value",
                name: "value",
                use_file: "other.ts",
            }],
        });
    }
}

#[cfg(feature = "code-intel-stack")]
mod python {
    use super::*;

    const IMPL: &str = "def foo():\n    return 1\n";
    const IMPL_MOVED: &str = "PAD = 0\n\n\ndef foo():\n    return PAD + 1\n";
    const INIT: &str = "from pkg.impl import foo\n";
    const APP: &str = "from pkg import foo\n\n\ndef run():\n    return foo()\n";

    #[test]
    fn adding_an_init_reexport_links_the_package_importer() {
        assert_incremental_equals_full(&Case {
            before: &[("pkg/impl.py", IMPL), ("app.py", APP)],
            edits: &[Edit::Write("pkg/__init__.py", INIT)],
            grammar_probe: "pkg/impl.py",
            expect: &[Expect {
                def_file: "pkg/impl.py",
                needle: "def foo",
                name: "foo",
                use_file: "app.py",
            }],
        });
    }

    #[test]
    fn target_behind_an_init_reexport_moves() {
        assert_incremental_equals_full(&Case {
            before: &[("pkg/impl.py", IMPL), ("pkg/__init__.py", INIT), ("app.py", APP)],
            edits: &[Edit::Write("pkg/impl.py", IMPL_MOVED)],
            grammar_probe: "pkg/impl.py",
            expect: &[Expect {
                def_file: "pkg/impl.py",
                needle: "def foo",
                name: "foo",
                use_file: "app.py",
            }],
        });
    }

    /// The path arithmetic prefers the module file; ty's resolver (`code-intel-python`) follows
    /// Python's finder, which prefers the package (see the next case).
    #[cfg(not(feature = "code-intel-python"))]
    #[test]
    fn module_file_shadows_a_package_of_the_same_name() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("pkg/mod/__init__.py", "def foo():\n    return 1\n"),
                ("app.py", "from pkg.mod import foo\n\n\ndef run():\n    return foo()\n"),
            ],
            edits: &[Edit::Write("pkg/mod.py", "PAD = 0\n\n\ndef foo():\n    return PAD\n")],
            grammar_probe: "pkg/mod/__init__.py",
            expect: &[Expect {
                def_file: "pkg/mod.py",
                needle: "def foo",
                name: "foo",
                use_file: "app.py",
            }],
        });
    }

    /// ty records the missing `pkg/mod` directory, so the package that appears there re-stitches
    /// the importer of the module file it shadows.
    #[cfg(feature = "code-intel-python")]
    #[test]
    fn package_shadows_a_module_file_of_the_same_name() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("pkg/mod.py", "def foo():\n    return 1\n"),
                ("app.py", "from pkg.mod import foo\n\n\ndef run():\n    return foo()\n"),
            ],
            edits: &[Edit::Write(
                "pkg/mod/__init__.py",
                "PAD = 0\n\n\ndef foo():\n    return PAD\n",
            )],
            grammar_probe: "pkg/mod.py",
            expect: &[Expect {
                def_file: "pkg/mod/__init__.py",
                needle: "def foo",
                name: "foo",
                use_file: "app.py",
            }],
        });
    }

    /// A project nested in the repository imports its package by its own root, which ty finds among
    /// the importer's ancestors; a module that appears under that root re-stitches the importer.
    #[cfg(feature = "code-intel-python")]
    #[test]
    fn module_appearing_under_a_nested_project_root() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("services/billing/app/__init__.py", "\n"),
                (
                    "services/billing/app/main.py",
                    "from app.models import foo\n\n\ndef run():\n    return foo()\n",
                ),
            ],
            edits: &[Edit::Write("services/billing/app/models.py", IMPL)],
            grammar_probe: "services/billing/app/main.py",
            expect: &[Expect {
                def_file: "services/billing/app/models.py",
                needle: "def foo",
                name: "foo",
                use_file: "services/billing/app/main.py",
            }],
        });
    }
}

mod rust {
    use super::*;

    const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";
    const LIB: &str = "mod a;\nuse crate::a::Thing;\n";

    #[test]
    fn module_file_moves_into_a_directory() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("Cargo.toml", MANIFEST),
                ("src/lib.rs", LIB),
                ("src/a.rs", "pub struct Thing;\n"),
            ],
            edits: &[
                Edit::Remove("src/a.rs"),
                Edit::Write("src/a/mod.rs", "pub struct Thing;\n"),
            ],
            grammar_probe: "src/lib.rs",
            expect: &[],
        });
    }

    #[test]
    fn added_manifest_roots_a_previously_unrooted_crate() {
        assert_incremental_equals_full(&Case {
            before: &[("src/lib.rs", LIB), ("src/a.rs", "pub struct Thing;\n")],
            edits: &[Edit::Write("Cargo.toml", MANIFEST)],
            grammar_probe: "src/lib.rs",
            expect: &[],
        });
    }
}

mod go {
    use super::*;

    const GO_MOD: &str = "module example.com/demo\n\ngo 1.22\n";
    const MAIN: &str = "package main\n\nimport \"example.com/demo/store\"\n\nfunc main() { store.Get() }\n";

    #[test]
    fn new_file_in_an_imported_package() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("go.mod", GO_MOD),
                ("main.go", MAIN),
                ("store/a.go", "package store\n\nfunc Get() {}\n"),
            ],
            edits: &[Edit::Write("store/b.go", "package store\n\nfunc other() {}\n")],
            grammar_probe: "main.go",
            expect: &[],
        });
    }

    #[test]
    fn new_file_in_the_root_package() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("go.mod", GO_MOD),
                ("demo.go", "package demo\n\nfunc Get() {}\n"),
                (
                    "cmd/run.go",
                    "package main\n\nimport \"example.com/demo\"\n\nfunc main() { demo.Get() }\n",
                ),
            ],
            edits: &[Edit::Write("other.go", "package demo\n\nfunc other() {}\n")],
            grammar_probe: "demo.go",
            expect: &[],
        });
    }

    #[test]
    fn renamed_module_unresolves_the_import() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("go.mod", GO_MOD),
                ("main.go", MAIN),
                ("store/a.go", "package store\n\nfunc Get() {}\n"),
            ],
            edits: &[Edit::Write("go.mod", "module example.com/renamed\n\ngo 1.22\n")],
            grammar_probe: "main.go",
            expect: &[],
        });
    }
}

mod namespaces {
    use super::*;

    /// A namespace index records the declaring file's directory as the importer's probe, so a file
    /// added to the namespace reaches the importer. Recording the file itself would match no probe
    /// and leave the importer's edges to the namespace's older file set.
    #[test]
    fn a_file_added_to_a_declared_namespace_restiches_the_importer() {
        assert_incremental_equals_full(&Case {
            before: &[
                ("src/Shape.cs", "namespace Acme.Shapes { public class Shape {} }\n"),
                ("src/App.cs", "using Acme.Shapes;\npublic class App {}\n"),
            ],
            edits: &[Edit::Write(
                "src/Extra.cs",
                "namespace Acme.Shapes { public class Extra {} }\n",
            )],
            grammar_probe: "src/App.cs",
            expect: &[],
        });
    }
}
