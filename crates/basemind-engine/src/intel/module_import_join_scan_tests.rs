//! The cross-file bindings of Rust, Kotlin, C#, Scala, Swift and Go, read back from a scanned index: the definition a
//! use resolves to, and how it follows an edit of the file that declares it.

use crate::config::ConfigV1;
use crate::index::view::IndexView;
use crate::path::RelPath;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

fn write(root: &std::path::Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn scan_repo(root: &std::path::Path, store: &mut Store) {
    let mut config = ConfigV1::with_defaults();
    config.code_intel.precise_resolution = true;
    scan(
        root,
        store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
}

fn scanned(files: &[(&str, &str)]) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, text) in files {
        write(dir.path(), rel, text);
    }
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open store");
    scan_repo(dir.path(), &mut store);
    (dir, store)
}

/// The byte of the first `needle` in `text` at or after the first `anchor`.
fn offset(text: &str, anchor: &str, needle: &str) -> u32 {
    let at = text.find(anchor).expect("anchor");
    (at + text[at..].find(needle).expect("needle")) as u32
}

fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
    let db = store.index_db.clone().expect("index");
    db.view()
        .definition_of(&RelPath::from(use_rel), use_start)
        .map(|(def, at)| (def.to_string(), at))
}

const CARGO: &str = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n";
const LIB: &str = "mod a;\nmod c;\n";
const A: &str = "pub fn ay() {}\n";
const A_MOVED: &str = "\n\npub fn ay() {}\n";
const C: &str = "use crate::a::ay;\npub fn sea() {\n    ay();\n}\n";

#[test]
fn a_rust_use_binds_to_its_item_and_follows_an_edit_of_the_file_that_declares_it() {
    let (dir, mut store) = scanned(&[
        ("Cargo.toml", CARGO),
        ("src/lib.rs", LIB),
        ("src/a.rs", A),
        ("src/c.rs", C),
    ]);
    let item = ("src/a.rs".to_string(), offset(A, "fn ay", "ay"));
    assert_eq!(
        definition(&store, "src/c.rs", offset(C, "    ay();", "ay")),
        Some(item.clone()),
        "the call"
    );
    assert_eq!(
        definition(&store, "src/c.rs", offset(C, "crate::a::ay", "ay")),
        Some(item),
        "the name the `use` binds"
    );

    write(dir.path(), "src/a.rs", "pub fn other() {}\n");
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/c.rs", offset(C, "    ay();", "ay")),
        None,
        "`a.rs` no longer declares `ay`, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "src/a.rs", A_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/c.rs", offset(C, "    ay();", "ay")),
        Some(("src/a.rs".to_string(), offset(A_MOVED, "fn ay", "ay"))),
        "the declaration moved"
    );
}

const FACADE_LIB: &str = "mod a;\nmod facade;\nmod glob;\nmod c;\nmod d;\n";
const FACADE: &str = "pub use crate::a::ay;\n";
const GLOB: &str = "pub use crate::a::*;\n";
const THROUGH_FACADE: &str = "use crate::facade::ay;\npub fn sea() {\n    ay();\n}\n";
const THROUGH_GLOB: &str = "use crate::glob::ay;\npub fn dee() {\n    ay();\n}\n";

#[test]
fn a_rust_use_through_a_pub_use_facade_binds_to_the_item_behind_it() {
    let (dir, mut store) = scanned(&[
        ("Cargo.toml", CARGO),
        ("src/lib.rs", FACADE_LIB),
        ("src/a.rs", A),
        ("src/facade.rs", FACADE),
        ("src/glob.rs", GLOB),
        ("src/c.rs", THROUGH_FACADE),
        ("src/d.rs", THROUGH_GLOB),
    ]);
    let item = ("src/a.rs".to_string(), offset(A, "fn ay", "ay"));
    assert_eq!(
        definition(&store, "src/c.rs", offset(THROUGH_FACADE, "    ay();", "ay")),
        Some(item.clone()),
        "the call through `pub use crate::a::ay`"
    );
    assert_eq!(
        definition(&store, "src/d.rs", offset(THROUGH_GLOB, "    ay();", "ay")),
        Some(item),
        "the call through `pub use crate::a::*`"
    );

    write(dir.path(), "src/a.rs", "pub fn other() {}\n");
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/c.rs", offset(THROUGH_FACADE, "    ay();", "ay")),
        None,
        "`a.rs` no longer declares `ay`, and the importer two hops away is re-stitched"
    );
}

const UTIL: &str = "package com.acme\n\nfun helper() {}\n";
const APP: &str = "package com.app\n\nimport com.acme.helper\n\nfun run() {\n    helper()\n}\n";

#[test]
fn a_kotlin_use_binds_to_the_declaration_of_its_import() {
    let (_dir, store) = scanned(&[("src/acme/Util.kt", UTIL), ("src/app/App.kt", APP)]);
    assert_eq!(
        definition(&store, "src/app/App.kt", offset(APP, "    helper()", "helper")),
        Some(("src/acme/Util.kt".to_string(), offset(UTIL, "fun helper", "helper")))
    );
}

const SHAPE: &str = "namespace Acme.Shapes;\n\npublic class Circle {}\n";
const SHAPE_USER: &str =
    "using Round = Acme.Shapes.Circle;\n\nnamespace App;\n\npublic class User {\n    Round field;\n}\n";

#[test]
fn a_csharp_using_alias_binds_to_the_type_it_names() {
    let (_dir, store) = scanned(&[("src/Circle.cs", SHAPE), ("src/User.cs", SHAPE_USER)]);
    let class = ("src/Circle.cs".to_string(), offset(SHAPE, "class Circle", "Circle"));
    assert_eq!(
        definition(&store, "src/User.cs", offset(SHAPE_USER, "Round =", "Round")),
        Some(class.clone()),
        "the alias the `using` binds"
    );
    assert_eq!(
        definition(&store, "src/User.cs", offset(SHAPE_USER, "    Round field", "Round")),
        Some(class),
        "the use of the alias"
    );
}

const SHAPES_BASE: &str = "namespace Acme.Shapes;\n\npublic class Base {}\n";
const SHAPES_DUPLICATE: &str = "namespace Acme.Shapes;\n\npublic class Circle {}\n";
const WHOLE_USER: &str = "using Acme.Shapes;\n\nnamespace App;\n\npublic class User {\n    Circle first = new Circle();\n    Base second;\n    Missing third;\n}\n";

#[test]
fn a_csharp_use_binds_through_a_namespace_using_only_when_one_file_declares_the_name() {
    let (dir, mut store) = scanned(&[
        ("src/Circle.cs", SHAPE),
        ("src/Base.cs", SHAPES_BASE),
        ("src/User.cs", WHOLE_USER),
    ]);
    let class = |text: &str, name: &str, file: &str| (file.to_string(), offset(text, "class", name));
    let circle = offset(WHOLE_USER, "    Circle first", "Circle");
    assert_eq!(
        definition(&store, "src/User.cs", circle),
        Some(class(SHAPE, "Circle", "src/Circle.cs")),
        "a name one file of the namespace declares"
    );
    assert_eq!(
        definition(&store, "src/User.cs", offset(WHOLE_USER, "new Circle", "Circle")),
        Some(class(SHAPE, "Circle", "src/Circle.cs"))
    );
    assert_eq!(
        definition(&store, "src/User.cs", offset(WHOLE_USER, "    Base second", "Base")),
        Some(class(SHAPES_BASE, "Base", "src/Base.cs"))
    );
    assert_eq!(
        definition(&store, "src/User.cs", offset(WHOLE_USER, "Missing third", "Missing")),
        None,
        "a name no file of the namespace declares"
    );

    write(dir.path(), "src/Duplicate.cs", SHAPES_DUPLICATE);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/User.cs", circle),
        None,
        "a second declaration of the name in the namespace leaves the use unbound"
    );
}

const KOTLIN_SHAPES: &str = "package com.acme\n\nclass Circle\n";
const KOTLIN_SHAPES_DUPLICATE: &str = "package com.acme\n\nclass Circle\n";
const KOTLIN_WHOLE: &str = "package com.app\n\nimport com.acme.*\nimport com.other.Thing as Alias\n\nfun run() {\n    val c = Circle()\n    val m = Missing()\n    val q = com.acme.Circle()\n}\n";

#[test]
fn a_kotlin_use_binds_through_a_wildcard_import_only_when_one_file_declares_the_name() {
    let (dir, mut store) = scanned(&[
        ("src/acme/Shapes.kt", KOTLIN_SHAPES),
        ("src/app/Whole.kt", KOTLIN_WHOLE),
    ]);
    let used = offset(KOTLIN_WHOLE, "val c", "Circle");
    assert_eq!(
        definition(&store, "src/app/Whole.kt", used),
        Some((
            "src/acme/Shapes.kt".to_string(),
            offset(KOTLIN_SHAPES, "class Circle", "Circle")
        ))
    );
    assert_eq!(
        definition(&store, "src/app/Whole.kt", offset(KOTLIN_WHOLE, "Missing()", "Missing")),
        None,
        "a name no file of the package declares"
    );
    assert_eq!(
        definition(
            &store,
            "src/app/Whole.kt",
            offset(KOTLIN_WHOLE, "com.acme.Circle()", "Circle")
        ),
        None,
        "a qualified name binds nothing"
    );

    write(dir.path(), "src/acme/Copy.kt", KOTLIN_SHAPES_DUPLICATE);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/app/Whole.kt", used),
        None,
        "a second declaration of the name in the package leaves the use unbound"
    );
}

const RUST_WHOLE_LIB: &str = "mod shapes;\nmod more;\nmod user;\n";
const RUST_SHAPES: &str = "pub struct Circle;\n";
const RUST_MORE: &str = "pub struct Square;\n";
const RUST_MORE_DUPLICATE: &str = "pub struct Square;\npub struct Circle;\n";
const RUST_USER: &str = "use crate::shapes::*;\nuse crate::more::*;\n\npub fn run() {\n    let _a = Circle;\n    let _b = Missing;\n    let _c = crate::shapes::Circle;\n}\n";

#[test]
fn a_rust_use_binds_through_a_glob_only_when_one_module_declares_the_name() {
    let (dir, mut store) = scanned(&[
        ("Cargo.toml", CARGO),
        ("src/lib.rs", RUST_WHOLE_LIB),
        ("src/shapes.rs", RUST_SHAPES),
        ("src/more.rs", RUST_MORE),
        ("src/user.rs", RUST_USER),
    ]);
    let used = offset(RUST_USER, "let _a", "Circle");
    assert_eq!(
        definition(&store, "src/user.rs", used),
        Some((
            "src/shapes.rs".to_string(),
            offset(RUST_SHAPES, "struct Circle", "Circle")
        ))
    );
    assert_eq!(
        definition(&store, "src/user.rs", offset(RUST_USER, "let _b", "Missing")),
        None,
        "a name no module of a glob declares"
    );
    assert_eq!(
        definition(
            &store,
            "src/user.rs",
            offset(RUST_USER, "crate::shapes::Circle", "Circle")
        ),
        None,
        "a qualified path binds nothing here"
    );

    write(dir.path(), "src/more.rs", RUST_MORE_DUPLICATE);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/user.rs", used),
        None,
        "a second declaration of the name behind another glob leaves the use unbound"
    );
}

const GO_MOD: &str = "module example.com/m\n\ngo 1.22\n";
const RUN: &str = "package svc\n\nfunc Run() {\n\thelper()\n}\n";
const HELPER: &str = "package svc\n\nfunc helper() {}\n";
const MAIN: &str = "package main\n\nimport \"example.com/m/svc\"\n\nfunc main() {\n\tsvc.Run()\n}\n";

#[test]
fn a_go_name_binds_across_the_files_of_its_package_and_through_its_import() {
    let (dir, mut store) = scanned(&[
        ("go.mod", GO_MOD),
        ("svc/run.go", RUN),
        ("svc/helper.go", HELPER),
        ("app/main.go", MAIN),
    ]);
    let helper_use = offset(RUN, "\thelper()", "helper");
    assert_eq!(
        definition(&store, "svc/run.go", helper_use),
        Some(("svc/helper.go".to_string(), offset(HELPER, "func helper", "helper")))
    );
    assert_eq!(
        definition(&store, "app/main.go", offset(MAIN, "svc.Run()", "Run")),
        Some(("svc/run.go".to_string(), offset(RUN, "func Run", "Run")))
    );

    std::fs::remove_file(dir.path().join("svc/helper.go")).expect("remove sibling");
    scan_repo(dir.path(), &mut store);
    assert_eq!(definition(&store, "svc/run.go", helper_use), None);
}

const NEW_A: &str = "package a\n\nfunc New() {}\n";
const NEW_B: &str = "package b\n\nfunc New() {}\n";
const BOTH: &str = "package main\n\nimport \"example.com/m/b\"\n\nfunc main() {\n\tb.New()\n}\n";

#[test]
fn a_go_qualified_call_binds_to_the_imported_package_and_not_to_another_of_the_same_name() {
    let (_dir, store) = scanned(&[
        ("go.mod", GO_MOD),
        ("a/a.go", NEW_A),
        ("b/b.go", NEW_B),
        ("app/main.go", BOTH),
    ]);
    assert_eq!(
        definition(&store, "app/main.go", offset(BOTH, "b.New()", "New")),
        Some(("b/b.go".to_string(), offset(NEW_B, "func New", "New")))
    );
}

const GO_RUN_V2: &str = "package svc\n\nfunc Run() {\n\thelper()\n\tother()\n}\n";
const HELPER_RENAMED: &str = "package svc\n\nfunc renamed() {}\n";
const HELPER_MOVED: &str = "package svc\n\n\n\nfunc helper() {}\n";
const HELPER_ELSEWHERE: &str = "package svc\n\nfunc helper() {}\nfunc other() {}\n";

#[test]
fn a_go_name_follows_an_edit_and_a_move_of_the_sibling_file_that_declares_it() {
    let (dir, mut store) = scanned(&[("go.mod", GO_MOD), ("svc/run.go", RUN), ("svc/helper.go", HELPER)]);
    let helper_use = offset(RUN, "\thelper()", "helper");
    assert_eq!(
        definition(&store, "svc/run.go", helper_use),
        Some(("svc/helper.go".to_string(), offset(HELPER, "func helper", "helper"))),
        "the first scan"
    );

    write(dir.path(), "svc/helper.go", HELPER_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "svc/run.go", helper_use),
        Some((
            "svc/helper.go".to_string(),
            offset(HELPER_MOVED, "func helper", "helper")
        )),
        "the declaration moved within the sibling, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "svc/helper.go", HELPER_RENAMED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "svc/run.go", helper_use),
        None,
        "the sibling no longer declares `helper`"
    );

    std::fs::remove_file(dir.path().join("svc/helper.go")).expect("remove sibling");
    write(dir.path(), "svc/util.go", HELPER_ELSEWHERE);
    write(dir.path(), "svc/run.go", GO_RUN_V2);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "svc/run.go", helper_use),
        Some((
            "svc/util.go".to_string(),
            offset(HELPER_ELSEWHERE, "func helper", "helper")
        )),
        "the declaration moved to a new file of the package"
    );
    assert_eq!(
        definition(&store, "svc/run.go", offset(GO_RUN_V2, "\tother()", "other")),
        Some((
            "svc/util.go".to_string(),
            offset(HELPER_ELSEWHERE, "func other", "other")
        ))
    );
}

const SCALA_UTIL: &str = "package com.acme\n\nclass Util {}\n";
const SCALA_UTIL_MOVED: &str = "package com.acme\n\n\n\nclass Util {}\n";
const SCALA_APP: &str = "package com.app\n\nimport com.acme.Util\n\nobject App {\n  val u = new Util()\n}\n";

#[test]
fn a_scala_import_binds_to_the_type_it_names_and_follows_an_edit_of_the_file_that_declares_it() {
    let (dir, mut store) = scanned(&[("src/acme/Util.scala", SCALA_UTIL), ("src/app/App.scala", SCALA_APP)]);
    let import = offset(SCALA_APP, "import com.acme.Util", "Util");
    assert_eq!(
        definition(&store, "src/app/App.scala", import),
        Some((
            "src/acme/Util.scala".to_string(),
            offset(SCALA_UTIL, "class Util", "Util")
        )),
        "the name the `import` binds"
    );

    write(dir.path(), "src/acme/Util.scala", SCALA_UTIL_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/app/App.scala", import),
        Some((
            "src/acme/Util.scala".to_string(),
            offset(SCALA_UTIL_MOVED, "class Util", "Util")
        )),
        "the type moved, and the unchanged importer is re-stitched"
    );

    write(
        dir.path(),
        "src/acme/Util.scala",
        "package com.acme\n\nclass Other {}\n",
    );
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/app/App.scala", import),
        None,
        "the file no longer declares the type"
    );
}

#[test]
fn a_scala_use_binds_through_its_import_to_the_type_it_names() {
    let (_dir, store) = scanned(&[("src/acme/Util.scala", SCALA_UTIL), ("src/app/App.scala", SCALA_APP)]);
    let used = offset(SCALA_APP, "new Util", "Util");
    assert_eq!(
        definition(&store, "src/app/App.scala", used),
        Some((
            "src/acme/Util.scala".to_string(),
            offset(SCALA_UTIL, "class Util", "Util")
        )),
        "the use of the imported type"
    );
}

const SCALA_SHAPES_WHOLE: &str =
    "package app\n\nimport com.acme._\n\nobject Whole {\n  val u = new Util()\n  val m = new Missing()\n}\n";
const SCALA_UTIL_DUPLICATE: &str = "package com.acme\n\nclass Util {}\n";

#[test]
fn a_scala_use_binds_through_a_wildcard_import_only_when_one_file_declares_the_name() {
    let (dir, mut store) = scanned(&[
        ("src/acme/Util.scala", SCALA_UTIL),
        ("src/app/Whole.scala", SCALA_SHAPES_WHOLE),
    ]);
    let used = offset(SCALA_SHAPES_WHOLE, "new Util", "Util");
    assert_eq!(
        definition(&store, "src/app/Whole.scala", used),
        Some((
            "src/acme/Util.scala".to_string(),
            offset(SCALA_UTIL, "class Util", "Util")
        ))
    );
    assert_eq!(
        definition(
            &store,
            "src/app/Whole.scala",
            offset(SCALA_SHAPES_WHOLE, "new Missing", "Missing")
        ),
        None,
        "a name no file of the package declares"
    );

    write(dir.path(), "src/acme/Copy.scala", SCALA_UTIL_DUPLICATE);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/app/Whole.scala", used),
        None,
        "a second declaration of the name in the package leaves the use unbound"
    );
}

const SWIFT_PACKAGE: &str =
    "let package = Package(name: \"P\", targets: [.target(name: \"Core\"), .executableTarget(name: \"App\")])\n";
const SWIFT_WIDGET: &str = "public struct Widget {}\n";
const SWIFT_WIDGET_MOVED: &str = "\n\npublic struct Widget {}\n";
const SWIFT_APP: &str = "import struct Core.Widget\n\nfinal class Holder {\n    let w = Widget()\n}\n";

#[test]
fn a_swift_use_binds_through_its_item_import_and_follows_an_edit_of_the_file_that_declares_it() {
    let (dir, mut store) = scanned(&[
        ("Package.swift", SWIFT_PACKAGE),
        ("Sources/Core/Widget.swift", SWIFT_WIDGET),
        ("Sources/App/Holder.swift", SWIFT_APP),
    ]);
    let import = offset(SWIFT_APP, "import struct", "Widget");
    let used = offset(SWIFT_APP, "let w", "Widget");
    for at in [import, used] {
        assert_eq!(
            definition(&store, "Sources/App/Holder.swift", at),
            Some((
                "Sources/Core/Widget.swift".to_string(),
                offset(SWIFT_WIDGET, "struct Widget", "Widget")
            )),
            "the name the import binds, and the use of it"
        );
    }

    write(dir.path(), "Sources/Core/Widget.swift", SWIFT_WIDGET_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "Sources/App/Holder.swift", used),
        Some((
            "Sources/Core/Widget.swift".to_string(),
            offset(SWIFT_WIDGET_MOVED, "struct Widget", "Widget")
        )),
        "the type moved, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "Sources/Core/Widget.swift", "public struct Other {}\n");
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "Sources/App/Holder.swift", used),
        None,
        "the file no longer declares the type"
    );
}

const SWIFT_APP_WHOLE: &str = "import Core\n\nfinal class Holder {\n    let w = Widget()\n}\n";

#[test]
fn a_swift_use_binds_through_a_module_wide_import_and_follows_an_edit_of_the_module() {
    let (dir, mut store) = scanned(&[
        ("Package.swift", SWIFT_PACKAGE),
        ("Sources/Core/Widget.swift", SWIFT_WIDGET),
        ("Sources/App/Holder.swift", SWIFT_APP_WHOLE),
    ]);
    let used = offset(SWIFT_APP_WHOLE, "let w", "Widget");
    assert_eq!(
        definition(&store, "Sources/App/Holder.swift", used),
        Some((
            "Sources/Core/Widget.swift".to_string(),
            offset(SWIFT_WIDGET, "struct Widget", "Widget")
        ))
    );

    write(dir.path(), "Sources/Core/Widget.swift", SWIFT_WIDGET_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "Sources/App/Holder.swift", used),
        Some((
            "Sources/Core/Widget.swift".to_string(),
            offset(SWIFT_WIDGET_MOVED, "struct Widget", "Widget")
        )),
        "the type moved, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "Sources/Core/Extra.swift", SWIFT_WIDGET);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "Sources/App/Holder.swift", used),
        None,
        "a second declaration of the name in the module leaves the use unbound"
    );
}

const RUN_MOVED: &str = "package svc\n\n\n\nfunc Run() {}\n";
const RUN_RENAMED: &str = "package svc\n\nfunc Walk() {}\n";

#[test]
fn a_go_import_use_follows_an_edit_of_the_file_that_declares_the_name() {
    let (dir, mut store) = scanned(&[("go.mod", GO_MOD), ("svc/run.go", RUN), ("app/main.go", MAIN)]);
    let call = offset(MAIN, "svc.Run()", "Run");

    write(dir.path(), "svc/run.go", RUN_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "app/main.go", call),
        Some(("svc/run.go".to_string(), offset(RUN_MOVED, "func Run", "Run"))),
        "the declaration moved, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "svc/run.go", RUN_RENAMED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "app/main.go", call),
        None,
        "the package no longer declares `Run`"
    );
}
