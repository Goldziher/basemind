//! A Go call through another package's import is graded `elsewhere`; a matching import, an alias
//! and a shadowing local keep their grade.

use super::grade_go_package_calls;
use crate::config::ConfigV1;
use crate::engine::MapCache;
use crate::engine::files::IndexedFiles;
use crate::engine::refs::resolution::UseSources;
use crate::engine::types::refs::{ReferenceHit, Resolution};
use crate::path::RelPath;
use crate::scanner::{ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    cache: MapCache,
}

fn write(root: &std::path::Path, name: &str, text: &str) {
    if let Some(parent) = std::path::Path::new(name).parent() {
        std::fs::create_dir_all(root.join(parent)).expect("parent dir");
    }
    std::fs::write(root.join(name), text).expect("write fixture file");
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, text) in files {
            write(dir.path(), name, text);
        }
        let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
        scan(
            dir.path(),
            &mut store,
            &ConfigV1::with_defaults(),
            ScanSource::WorkingTree,
            crate::scanner::EmbedMode::Inline,
            crate::retrieval_wiring::backend(),
        )
        .expect("scan");
        let cache = MapCache::build(&store, 0);
        Self { dir, store, cache }
    }

    /// Grade the call at `snippet` in `path` of `definition`'s page, at the callee field the Go
    /// query records (the offset production passes).
    fn grade(&self, definition: &str, path: &str, snippet: &str, callee: &str) -> Resolution {
        let bytes = std::fs::read(self.dir.path().join(path)).expect("read use file");
        let at = memchr::memmem::find(&bytes, snippet.as_bytes()).expect("the call");
        let start = at + snippet.rfind('.').map_or(0, |dot| dot + 1);
        let mut hits = [ReferenceHit {
            path: RelPath::from(path),
            line: 1,
            column: 0,
            callee: callee.to_string(),
            resolution: Resolution::NameOnly,
            elide_resolution: false,
            shared_line: false,
            stale: false,
            ambiguous: false,
        }];
        let index = crate::index::view::StandaloneView(self.store.index_db.clone().expect("fjall index"));
        let mut sources = UseSources::new(IndexedFiles::contained(self.dir.path()), &self.cache);
        grade_go_package_calls(
            &index,
            &mut sources,
            &mut hits,
            &[u32::try_from(start).expect("offset")],
            &RelPath::from(definition),
            callee,
        );
        hits[0].resolution
    }
}

const A: &str = "a/a.go";
const B: &str = "b/b.go";

fn packages() -> Vec<(&'static str, &'static str)> {
    vec![
        (A, "package a\n\nfunc New() {}\n"),
        (B, "package b\n\nfunc New() {}\n"),
        ("main.go", "package main\n\nimport \"x/b\"\n\nfunc main() { b.New() }\n"),
        ("use.go", "package main\n\nimport \"x/a\"\n\nfunc use() { a.New() }\n"),
        (
            "alias.go",
            "package main\n\nimport z \"x/a\"\n\nfunc alias() { z.New() }\n",
        ),
        (
            "local.go",
            "package main\n\nfunc local() {\n\tb := Thing{}\n\tb.New()\n}\n",
        ),
        (
            "shadow_import.go",
            "package main\n\nimport \"x/b\"\n\nfunc shadow() {\n\tb := Thing{}\n\tb.New()\n}\n",
        ),
        (
            "shadow.go",
            "package main\n\nimport \"x/b\"\n\ntype Builder struct{}\n\nfunc shadow(db *Builder) { db.New() }\n",
        ),
        (
            "chained.go",
            "package main\n\nimport \"x/log\"\n\ntype Logger struct{}\n\nfunc (Logger) New() {}\n\ntype S struct{ log Logger }\n\nfunc (s S) Run() { s.log.New() }\n",
        ),
        ("b/use.go", "package b\n\nimport \"x/b\"\n\nfunc use() { b.New() }\n"),
    ]
}

/// `b.New()` where `b` imports a different package is not a caller of `a.New`.
#[test]
fn a_call_through_another_packages_import_is_elsewhere() {
    let fixture = Fixture::new(&packages());
    assert_eq!(fixture.grade(A, "main.go", "b.New", "New"), Resolution::Elsewhere);
}

/// The matching import, an alias of it, and a package-qualified call in the definition's own
/// package all stay name-only.
#[test]
fn a_matching_import_an_alias_and_the_own_package_stay_name_only() {
    let fixture = Fixture::new(&packages());
    assert_eq!(fixture.grade(A, "use.go", "a.New", "New"), Resolution::NameOnly);
    assert_eq!(fixture.grade(A, "alias.go", "z.New", "New"), Resolution::NameOnly);
    assert_eq!(fixture.grade(B, "b/use.go", "b.New", "New"), Resolution::NameOnly);
}

/// A local declared inside the file shadows the import of the same name, so its call stays local.
#[test]
fn a_local_shadowing_an_import_is_not_elsewhere() {
    let fixture = Fixture::new(&packages());
    assert_eq!(
        fixture.grade(A, "shadow_import.go", "b.New", "New"),
        Resolution::NameOnly
    );
}

/// A receiver the file never imports is a local variable, not a package.
#[test]
fn a_local_variable_named_like_a_package_stays_name_only() {
    let fixture = Fixture::new(&packages());
    assert_eq!(fixture.grade(A, "local.go", "b.New", "New"), Resolution::NameOnly);
}

/// A receiver that is itself a selector field (`s.log.New()`) is a struct field, not a package.
#[test]
fn a_field_receiver_stays_name_only_even_when_the_file_imports_that_name() {
    let fixture = Fixture::new(&packages());
    assert_eq!(fixture.grade(A, "chained.go", "log.New", "New"), Resolution::NameOnly);
}

/// A parameter or local that shadows an import of the same name is still a variable: the file binds
/// it, so the name coincidence is no proof of a package call.
#[test]
fn a_shadowing_local_stays_name_only_even_when_the_file_imports_that_name() {
    let fixture = Fixture::new(&packages());
    assert_eq!(fixture.grade(A, "shadow.go", "db.New", "New"), Resolution::NameOnly);
}

/// A plain call names no receiver, and a file at the repository root has no package directory to
/// compare, so neither is graded.
#[test]
fn a_plain_call_or_a_root_definition_is_not_graded() {
    let fixture = Fixture::new(&[
        ("main.go", "package main\n\nfunc main() { New() }\n"),
        ("a/a.go", "package a\n\nfunc New() {}\n"),
        ("root.go", "package root\n\nfunc New() {}\n"),
    ]);
    assert_eq!(fixture.grade(A, "main.go", "New()", "New"), Resolution::NameOnly);
    assert_eq!(
        fixture.grade("root.go", "root.go", "New()", "New"),
        Resolution::NameOnly
    );
}

#[test]
fn import_specs_parse_in_every_spelling() {
    assert_eq!(
        super::parse_go_imports("import \"x/a\""),
        [("a".to_string(), "x/a".to_string())]
    );
    assert_eq!(
        super::parse_go_imports("import z \"x/a\""),
        [("z".to_string(), "x/a".to_string())]
    );
    assert_eq!(
        super::parse_go_imports("import (\n\t// a comment\n\n\t\"fmt\"\n\tz \"x/a\" // trailing\n\t_ \"x/blank\"\n)"),
        [
            ("fmt".to_string(), "fmt".to_string()),
            ("z".to_string(), "x/a".to_string()),
        ]
    );
    assert_eq!(
        super::parse_go_imports("import (\n\t/* a block comment */ `x/raw`\n)"),
        [("raw".to_string(), "x/raw".to_string())]
    );
}

#[test]
fn a_selector_chain_is_a_field_chain_call_and_a_single_selector_is_not() {
    let source = b"x.y.Run()\nz.Run()\nRun()\n";
    let at = |nth: usize| {
        let found = source
            .windows(3)
            .enumerate()
            .filter(|(_, window)| *window == b"Run")
            .nth(nth);
        u32::try_from(found.expect("Run").0).expect("offset")
    };
    assert!(super::is_field_chain_call(source, at(0), "Run"));
    assert!(!super::is_field_chain_call(source, at(1), "Run"));
    assert!(!super::is_field_chain_call(source, at(2), "Run"));
}
