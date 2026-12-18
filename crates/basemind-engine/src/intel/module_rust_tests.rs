//! Tests of Rust file-level module resolution.

use super::*;
use crate::index::keys::EdgeKinds;
use crate::intel::module_seam::ModuleAnswer;
use crate::intel::resolver::ProbeSet;

fn paths(raw: &str) -> Vec<String> {
    use_paths(raw).into_iter().map(|path| path.join("::")).collect()
}

#[test]
fn use_trees_expand_to_leaf_paths() {
    assert_eq!(paths("use crate::a::B;"), ["crate::a::B"]);
    assert_eq!(
        paths("pub(crate) use crate::a::{self, b::C as D, e::*, /* x */ f};"),
        ["crate::a", "crate::a::b::C", "crate::a::e", "crate::a::f"]
    );
    assert_eq!(paths("use super::*;"), ["super"]);
    assert_eq!(paths("use ::std::fmt;"), ["::std::fmt"]);
    assert_eq!(
        paths("use std::{fmt, io::{self, Read}};"),
        ["std::fmt", "std::io", "std::io::Read"]
    );
    assert_eq!(paths("pub use r#async::run;"), ["async::run"]);
    assert_eq!(paths("use a::b as _;"), ["a::b"]);
    assert!(paths("extern crate foo;").is_empty());

    let binds = |raw: &str| -> Vec<Option<String>> { use_leaves(raw).into_iter().map(|leaf| leaf.binds).collect() };
    assert_eq!(
        binds("use crate::a::{self, b::C as D, e::*, f as _};"),
        [Some("a".to_string()), Some("D".to_string()), None, None]
    );
    assert_eq!(binds("use std::io::{self as stdio};"), [Some("stdio".to_string())]);
}

#[test]
fn path_attribute_reads_the_attribute_above_a_module() {
    let src = b"#[cfg(unix)]\n#[path = \"sys/unix.rs\"]\n// the platform layer\nmod sys;\n";
    let at = src.windows(4).position(|w| w == b"mod ").unwrap();
    assert_eq!(path_attribute(src, at).as_deref(), Some("sys/unix.rs"));
    let plain = b"fn f() {}\nmod a;\n";
    let at = plain.windows(4).position(|w| w == b"mod ").unwrap();
    assert_eq!(path_attribute(plain, at), None);
    assert_eq!(normalize("a/./b/../c.rs").as_deref(), Some("a/c.rs"));
    assert_eq!(normalize("../x.rs"), None);
}

#[test]
fn module_paths_follow_the_crate_layout() {
    let layout = CrateLayout::new(
        "core/src".to_string(),
        vec!["core/src/lib.rs".to_string(), "core/src/main.rs".to_string()],
    );
    assert_eq!(module_path(&layout, "core/src/lib.rs"), Some(vec![]));
    assert_eq!(module_path(&layout, "core/src/main.rs"), Some(vec![]));
    assert_eq!(module_path(&layout, "core/src/a/mod.rs"), Some(vec!["a".to_string()]));
    assert_eq!(
        module_path(&layout, "core/src/a/b.rs"),
        Some(vec!["a".to_string(), "b".to_string()])
    );
    assert_eq!(module_path(&layout, "other/x.rs"), None);
}

fn symbol(name: &str, kind: SymbolKind, start: usize, end: usize) -> Symbol {
    Symbol {
        name: name.to_string(),
        kind,
        start_byte: start as u32,
        end_byte: end as u32,
        start_row: 0,
        start_col: 0,
        signature: None,
        decorators: Vec::new(),
        scope: Default::default(),
    }
}

/// An outline of `source` with its `mod` and `enum` items and `use`/`extern crate` declarations,
/// found by line, as the L1 extractor records them.
fn outline(source: &str) -> (Vec<Symbol>, Vec<Import>) {
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut offset = 0;
    let mut open: Vec<(String, usize)> = Vec::new();
    for line in source.split_inclusive('\n') {
        let text = line.trim();
        let start = offset + line.find(text).unwrap_or(0);
        if let Some(rest) = text.strip_prefix("pub ").unwrap_or(text).strip_prefix("mod ") {
            let name = rest.trim_end_matches([';', '{', ' ', '}']).to_string();
            if text.ends_with([';', '}']) {
                symbols.push(symbol(&name, SymbolKind::Module, start, start + text.len()));
            } else {
                open.push((name, start));
            }
        } else if let Some(rest) = text.strip_prefix("enum ") {
            let name = rest.split([' ', '{']).next().unwrap().to_string();
            symbols.push(symbol(&name, SymbolKind::Enum, start, start + text.len()));
        } else if text == "}" {
            let (name, start) = open.pop().unwrap();
            symbols.push(symbol(
                &name,
                SymbolKind::Module,
                start,
                offset + line.find('}').unwrap() + 1,
            ));
        } else if text.starts_with("use ") || text.starts_with("pub use ") {
            imports.push(Import {
                module: None,
                raw: text.to_string(),
                start_byte: start as u32,
                end_byte: (start + text.len()) as u32,
            });
        } else if let Some(rest) = text.strip_prefix("extern crate ") {
            imports.push(Import {
                module: Some(rest.trim_end_matches(';').split(' ').next().unwrap().to_string()),
                raw: text.to_string(),
                start_byte: start as u32,
                end_byte: (start + text.len()) as u32,
            });
        }
        offset += line.len();
    }
    (symbols, imports)
}

/// Resolve `importer` in a repository holding `files` (all indexed) on disk.
fn resolve(files: &[(&str, &str)], importer: &str) -> (Vec<(String, ModuleTarget)>, ProbeSet) {
    resolve_with(files, importer, None)
}

/// [`resolve`], asking `helper` (the rust-analyzer component's seam) about internal `use` paths.
fn resolve_with(
    files: &[(&str, &str)],
    importer: &str,
    helper: Option<Arc<dyn SeamResolver>>,
) -> (Vec<(String, ModuleTarget)>, ProbeSet) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let indexed: AHashSet<String> = files
        .iter()
        .filter(|(rel, _)| rel.ends_with(".rs"))
        .map(|(rel, _)| (*rel).to_string())
        .collect();
    let lookup = |rel: &str| indexed.contains(rel);
    let source = files.iter().find(|(rel, _)| *rel == importer).unwrap().1;
    let mut probes = ProbeSet::default();
    let (symbols, imports) = outline(source);
    let content_hash = crate::hashing::hex(&crate::hashing::hash_bytes(source.as_bytes()));
    let imports = RustModules::default().with_helper(helper).resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        importer,
        &content_hash,
        &symbols,
        &imports,
    );
    let out = imports
        .into_iter()
        .map(|import| (import.specifier, import.target))
        .collect();
    (out, probes)
}

fn files(rels: &[&str]) -> ModuleTarget {
    ModuleTarget::Files(rels.iter().map(|rel| (*rel).to_string()).collect())
}

const MANIFEST: &str = "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1\"\n";

#[test]
fn mod_declarations_load_sibling_and_nested_module_files() {
    let lib = "mod a;\npub mod b;\nmod gone;\n#[path = \"sys/unix.rs\"]\nmod sys;\nmod inline {\n    mod deep;\n}\n";
    let (resolved, probes) = resolve(
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", lib),
            ("src/a.rs", "mod c;\n"),
            ("src/a/c.rs", ""),
            ("src/b/mod.rs", ""),
            ("src/sys/unix.rs", ""),
            ("src/inline/deep.rs", ""),
        ],
        "src/lib.rs",
    );
    assert_eq!(
        resolved,
        [
            ("mod a".to_string(), files(&["src/a.rs"])),
            ("mod b".to_string(), files(&["src/b/mod.rs"])),
            ("mod gone".to_string(), ModuleTarget::Unresolved),
            ("mod sys".to_string(), files(&["src/sys/unix.rs"])),
            ("mod deep".to_string(), files(&["src/inline/deep.rs"])),
        ]
    );
    assert!(probes.contains("src/gone.rs") && probes.contains("src/gone/mod.rs"));
    assert!(probes.contains("src/Cargo.toml") && probes.contains("Cargo.toml"));

    let (resolved, _) = resolve(
        &[("Cargo.toml", MANIFEST), ("src/a.rs", "mod c;\n"), ("src/a/c.rs", "")],
        "src/a.rs",
    );
    assert_eq!(resolved, [("mod c".to_string(), files(&["src/a/c.rs"]))]);
}

#[test]
fn use_paths_resolve_to_the_longest_module_file() {
    let b = "use crate::a::Thing;\nuse crate::a::c::{self, Deep};\nuse crate::Root;\nuse super::sibling::f;\n\
             use self::inner::g;\nuse std::fmt;\nuse serde::Serialize;\nextern crate alloc;\nmod inner;\n\
             mod tests {\n    use super::*;\n    use super::super::a::Thing;\n}\n";
    let (resolved, _) = resolve(
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", ""),
            ("src/a.rs", ""),
            ("src/a/c.rs", ""),
            ("src/m/mod.rs", ""),
            ("src/m/b.rs", b),
            ("src/m/sibling.rs", ""),
            ("src/m/b/inner.rs", ""),
        ],
        "src/m/b.rs",
    );
    assert_eq!(
        resolved,
        [
            ("crate::a::Thing".to_string(), files(&["src/a.rs"])),
            ("crate::a::c".to_string(), files(&["src/a/c.rs"])),
            ("crate::a::c::Deep".to_string(), files(&["src/a/c.rs"])),
            ("crate::Root".to_string(), files(&["src/lib.rs"])),
            ("super::sibling::f".to_string(), files(&["src/m/sibling.rs"])),
            ("self::inner::g".to_string(), files(&["src/m/b/inner.rs"])),
            ("std::fmt".to_string(), ModuleTarget::External),
            ("serde::Serialize".to_string(), ModuleTarget::External),
            ("extern crate alloc".to_string(), ModuleTarget::External),
            ("mod inner".to_string(), files(&["src/m/b/inner.rs"])),
            ("super".to_string(), ModuleTarget::SelfFile),
            ("super::super::a::Thing".to_string(), files(&["src/m/mod.rs"])),
        ]
    );
}

#[test]
fn crate_roots_cover_binaries_tests_and_a_missing_manifest() {
    let (resolved, _) = resolve(
        &[
            ("tool/Cargo.toml", MANIFEST),
            ("tool/src/bin/cli.rs", "mod args;\nuse crate::args::Args;\n"),
            ("tool/src/bin/args.rs", ""),
            ("tool/tests/it.rs", "mod common;\n"),
            ("tool/tests/common/mod.rs", ""),
        ],
        "tool/src/bin/cli.rs",
    );
    assert_eq!(
        resolved,
        [
            ("mod args".to_string(), files(&["tool/src/bin/args.rs"])),
            ("crate::args::Args".to_string(), files(&["tool/src/bin/args.rs"])),
        ]
    );
    let (resolved, _) = resolve(
        &[
            ("tool/Cargo.toml", MANIFEST),
            ("tool/tests/it.rs", "mod common;\n"),
            ("tool/tests/common/mod.rs", ""),
        ],
        "tool/tests/it.rs",
    );
    assert_eq!(
        resolved,
        [("mod common".to_string(), files(&["tool/tests/common/mod.rs"]))]
    );

    let (resolved, _) = resolve(
        &[
            ("Cargo.toml", MANIFEST),
            (
                "tests/suite.rs",
                "#[path = \"suite/case.rs\"]\nmod case;\nfn shared() {}\n",
            ),
            ("tests/suite/case.rs", "use super::shared;\n"),
        ],
        "tests/suite/case.rs",
    );
    assert_eq!(resolved, [("super::shared".to_string(), files(&["tests/suite.rs"]))]);

    let (resolved, _) = resolve(&[("loose/x.rs", "use crate::y::Z;\n")], "loose/x.rs");
    assert_eq!(resolved, [("crate::y::Z".to_string(), ModuleTarget::Unresolved)]);
}

#[test]
fn a_lib_or_main_file_that_is_no_crate_root_is_a_module() {
    let (resolved, _) = resolve(
        &[
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", "mod foo;\n"),
            ("src/foo.rs", "mod main;\n"),
            ("src/foo/main.rs", "mod helper;\nuse self::helper::X;\n"),
            ("src/foo/main/helper.rs", ""),
            ("src/foo/helper.rs", ""),
        ],
        "src/foo/main.rs",
    );
    assert_eq!(
        resolved,
        [
            ("mod helper".to_string(), files(&["src/foo/main/helper.rs"])),
            ("self::helper::X".to_string(), files(&["src/foo/main/helper.rs"])),
        ]
    );

    let (resolved, _) = resolve(
        &[
            ("Cargo.toml", MANIFEST),
            ("examples/demo/main.rs", "mod lib;\n"),
            (
                "examples/demo/lib.rs",
                "mod inner;\nuse self::inner::Y;\nuse super::Z;\n",
            ),
            ("examples/demo/lib/inner.rs", ""),
            ("examples/demo/inner.rs", ""),
        ],
        "examples/demo/lib.rs",
    );
    assert_eq!(
        resolved,
        [
            ("mod inner".to_string(), files(&["examples/demo/lib/inner.rs"])),
            ("self::inner::Y".to_string(), files(&["examples/demo/lib/inner.rs"])),
            ("super::Z".to_string(), files(&["examples/demo/main.rs"])),
        ]
    );

    // Without a `Cargo.toml` there is no layout, so the name is all there is to go on.
    let (resolved, _) = resolve(&[("loose/main.rs", "mod a;\n"), ("loose/a.rs", "")], "loose/main.rs");
    assert_eq!(resolved, [("mod a".to_string(), files(&["loose/a.rs"]))]);
}

#[test]
fn cargo_toml_targets_are_crate_roots() {
    let manifest = "[package]\nname = \"demo\"\n\n[lib]\npath = \"core/lib.rs\"\n\n\
                    [[bin]]\nname = \"gen\"\npath = \"tools/gen/main.rs\"\n\n\
                    [[bin]]\nname = \"tool\"\npath = \"src/tool/main.rs\"\n";
    let repo = [
        ("Cargo.toml", manifest),
        ("core/lib.rs", "mod a;\nmod b;\n"),
        ("core/a.rs", "use crate::b::B;\nuse crate::Root;\n"),
        ("core/b.rs", ""),
        ("tools/gen/main.rs", "mod opts;\nuse crate::opts::O;\n"),
        ("tools/gen/opts.rs", "use crate::Run;\n"),
        ("src/lib.rs", ""),
        ("src/tool/main.rs", "mod args;\n"),
        ("src/tool/args.rs", "use crate::Root;\n"),
    ];
    let (resolved, _) = resolve(&repo, "core/a.rs");
    assert_eq!(
        resolved,
        [
            ("crate::b::B".to_string(), files(&["core/b.rs"])),
            ("crate::Root".to_string(), files(&["core/lib.rs"])),
        ]
    );
    let (resolved, _) = resolve(&repo, "tools/gen/main.rs");
    assert_eq!(
        resolved,
        [
            ("mod opts".to_string(), files(&["tools/gen/opts.rs"])),
            ("crate::opts::O".to_string(), files(&["tools/gen/opts.rs"])),
        ]
    );
    let (resolved, _) = resolve(&repo, "tools/gen/opts.rs");
    assert_eq!(resolved, [("crate::Run".to_string(), files(&["tools/gen/main.rs"]))]);
    let (resolved, _) = resolve(&repo, "src/tool/main.rs");
    assert_eq!(resolved, [("mod args".to_string(), files(&["src/tool/args.rs"]))]);
    let (resolved, _) = resolve(&repo, "src/tool/args.rs");
    assert_eq!(resolved, [("crate::Root".to_string(), files(&["src/tool/main.rs"]))]);
}

#[test]
fn a_shared_test_module_resolves_against_every_test_crate_including_it() {
    let common = "mod fixtures;\nuse crate::common::fixtures::F;\nuse crate::Shared;\nuse super::Shared as S;\n";
    let repo = [
        ("Cargo.toml", MANIFEST),
        ("tests/b.rs", "mod common;\n"),
        ("tests/a.rs", "mod common;\nstruct Shared;\n"),
        ("tests/c.rs", "// mod common;\nmod commons;\n"),
        ("tests/d.rs", "mod common {\n}\n"),
        ("tests/common/mod.rs", common),
        ("tests/common/fixtures.rs", "use crate::common::F;\n"),
        ("tests/x/main.rs", "mod util;\n"),
        ("tests/x/util.rs", "use crate::Root;\n"),
    ];
    let (resolved, probes) = resolve(&repo, "tests/common/mod.rs");
    assert_eq!(
        resolved,
        [
            ("mod fixtures".to_string(), files(&["tests/common/fixtures.rs"])),
            (
                "crate::common::fixtures::F".to_string(),
                files(&["tests/common/fixtures.rs"])
            ),
            ("crate::Shared".to_string(), files(&["tests/a.rs", "tests/b.rs"])),
            ("super::Shared".to_string(), files(&["tests/a.rs", "tests/b.rs"])),
        ]
    );
    assert!(
        probes.contains("tests"),
        "a test crate added to tests/ must re-stitch the module"
    );
    let (resolved, _) = resolve(&repo, "tests/common/fixtures.rs");
    assert_eq!(
        resolved,
        [("crate::common::F".to_string(), files(&["tests/common/mod.rs"]))]
    );
    let (resolved, _) = resolve(&repo, "tests/x/util.rs");
    assert_eq!(resolved, [("crate::Root".to_string(), files(&["tests/x/main.rs"]))]);
}

#[test]
fn a_module_declaration_is_its_own_kind_and_a_use_an_import() {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "mod a;\nuse a::X;\n"),
        ("src/a.rs", ""),
    ] {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let source = "mod a;\nuse a::X;\n";
    let (symbols, imports) = outline(source);
    let lookup = |rel: &str| rel.ends_with(".rs");
    let mut probes = ProbeSet::default();
    let resolved = RustModules::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        "src/lib.rs",
        &crate::hashing::hex(&crate::hashing::hash_bytes(source.as_bytes())),
        &symbols,
        &imports,
    );
    let kinds: Vec<(&str, EdgeKinds)> = resolved
        .iter()
        .map(|import| (import.specifier.as_str(), import.kind))
        .collect();
    assert_eq!(kinds, [("mod a", EdgeKinds::MODULE_DECL), ("a::X", EdgeKinds::IMPORT)]);
}

/// A path starting at a crate name: the standard library and declared dependencies are external,
/// a path through a name the file binds is no edge, and an undeclared name is unresolved.
#[test]
fn crate_paths_classify_as_std_dependency_in_scope_or_unresolved() {
    let manifest = "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1\"\nfancy-regex = \"0.1\"\n\n\
                    [dev-dependencies]\nproptest = \"1\"\n";
    let lib = "use std::fmt;\nuse core::mem;\nuse alloc::vec::Vec;\nuse ::proc_macro::TokenStream;\n\
               use serde::Serialize;\nuse fancy_regex::Regex;\nuse proptest::prelude::Strategy;\nuse std::io;\n\
               use io::Write;\nuse Kind::A;\nuse Kind as K;\nuse undeclared::Thing;\nuse ::nowhere::X;\nextern crate test;\n\
               extern crate gone;\nenum Kind {}\n";
    let (resolved, probes) = resolve(&[("Cargo.toml", manifest), ("src/lib.rs", lib)], "src/lib.rs");
    assert_eq!(
        resolved,
        [
            ("std::fmt".to_string(), ModuleTarget::External),
            ("core::mem".to_string(), ModuleTarget::External),
            ("alloc::vec::Vec".to_string(), ModuleTarget::External),
            ("::proc_macro::TokenStream".to_string(), ModuleTarget::External),
            ("serde::Serialize".to_string(), ModuleTarget::External),
            ("fancy_regex::Regex".to_string(), ModuleTarget::External),
            ("proptest::prelude::Strategy".to_string(), ModuleTarget::External),
            ("std::io".to_string(), ModuleTarget::External),
            ("io::Write".to_string(), ModuleTarget::InScope),
            ("Kind::A".to_string(), ModuleTarget::InScope),
            ("Kind".to_string(), ModuleTarget::InScope),
            ("undeclared::Thing".to_string(), ModuleTarget::Unresolved),
            ("::nowhere::X".to_string(), ModuleTarget::Unresolved),
            ("extern crate test".to_string(), ModuleTarget::External),
            ("extern crate gone".to_string(), ModuleTarget::Unresolved),
        ]
    );
    assert!(probes.contains("Cargo.toml"));

    let (resolved, _) = resolve(
        &[
            ("Cargo.toml", manifest),
            ("src/lib.rs", "mod m;\n"),
            ("src/m.rs", "pub enum Fate {}\n"),
            ("src/user.rs", "use crate::m::*;\nuse Fate::Live;\n"),
        ],
        "src/user.rs",
    );
    assert_eq!(
        resolved,
        [
            ("crate::m".to_string(), files(&["src/m.rs"])),
            ("Fate::Live".to_string(), ModuleTarget::InScope),
        ],
        "a glob `use` may have brought the name in"
    );

    // With no `Cargo.toml` nothing says which crates exist.
    let (resolved, _) = resolve(&[("loose/x.rs", "use undeclared::Thing;\n")], "loose/x.rs");
    assert_eq!(resolved, [("undeclared::Thing".to_string(), ModuleTarget::External)]);
}

/// A crate of the workspace, named through a path dependency, a `workspace = true` dependency or
/// the package's own library from its tests, resolves into that crate's module files.
#[test]
fn workspace_crate_paths_resolve_into_the_member_crate() {
    let root = "[package]\nname = \"app\"\n\n[dependencies]\n\
                agents = { package = \"app-agents\", path = \"crates/agents\" }\nshared.workspace = true\n\n\
                [workspace]\nmembers = [\"crates/*\"]\n\n\
                [workspace.dependencies]\nshared = { path = \"crates/shared\" }\n";
    let main = "use agents::session::Session;\nuse agents::Root;\nuse shared::Thing;\nuse agents::gone::X;\n";
    let repo = [
        ("Cargo.toml", root),
        ("src/main.rs", main),
        ("src/lib.rs", "pub mod engine;\n"),
        ("src/engine.rs", ""),
        ("tests/it.rs", "use app::engine::run;\nuse app::Top;\n"),
        ("crates/agents/Cargo.toml", "[package]\nname = \"app-agents\"\n"),
        ("crates/agents/src/lib.rs", "pub mod session;\n"),
        ("crates/agents/src/session.rs", ""),
        (
            "crates/shared/Cargo.toml",
            "[package]\nname = \"shared\"\n\n[lib]\npath = \"lib.rs\"\n",
        ),
        ("crates/shared/lib.rs", ""),
    ];
    let (resolved, probes) = resolve(&repo, "src/main.rs");
    assert_eq!(
        resolved,
        [
            (
                "agents::session::Session".to_string(),
                files(&["crates/agents/src/session.rs"])
            ),
            ("agents::Root".to_string(), files(&["crates/agents/src/lib.rs"])),
            ("shared::Thing".to_string(), files(&["crates/shared/lib.rs"])),
            ("agents::gone::X".to_string(), files(&["crates/agents/src/lib.rs"])),
        ]
    );
    assert!(
        probes.contains("crates/agents/Cargo.toml") && probes.contains("crates/shared/Cargo.toml"),
        "a member's manifest decides its library root"
    );
    let (resolved, _) = resolve(&repo, "tests/it.rs");
    assert_eq!(
        resolved,
        [
            ("app::engine::run".to_string(), files(&["src/engine.rs"])),
            ("app::Top".to_string(), files(&["src/lib.rs"])),
        ]
    );

    let (resolved, _) = resolve(
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\n\n[dependencies]\nlost = { path = \"crates/lost\" }\n",
            ),
            ("src/lib.rs", "use lost::X;\n"),
        ],
        "src/lib.rs",
    );
    assert_eq!(
        resolved,
        [("lost::X".to_string(), ModuleTarget::Unresolved)],
        "a path dependency with no indexed library root"
    );
}

/// A stand-in for the rust-analyzer component: answers by spelled path and records what it was asked.
struct Analyzer {
    answers: Vec<(&'static str, &'static str)>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl Analyzer {
    fn answering(answers: &[(&'static str, &'static str)]) -> Arc<Self> {
        Arc::new(Self {
            answers: answers.to_vec(),
            asked: std::sync::Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl SeamResolver for Analyzer {
    fn resolve(&self, _importer: &str, import: &ImportEdge) -> ModuleAnswer {
        self.asked.lock().unwrap().push(import.specifier.clone());
        let reads = vec!["vendor/analysis.rs".to_string()];
        match self.answers.iter().find(|(spelled, _)| *spelled == import.specifier) {
            Some((_, file)) => ModuleAnswer::hit(RelPath::new((*file).to_string()), reads),
            None => ModuleAnswer::missed(reads),
        }
    }

    fn resolve_submodule(&self, _importer: &str, _package: Option<&RelPath>, _import: &ImportEdge) -> ModuleAnswer {
        ModuleAnswer::none()
    }
}

const FACADE: &[(&str, &str)] = &[
    ("Cargo.toml", MANIFEST),
    ("src/lib.rs", ""),
    ("src/a.rs", "pub use crate::b::Thing;\n"),
    ("src/b.rs", ""),
    ("src/m.rs", "use crate::a::Thing;\nuse crate::a::*;\nuse std::fmt;\n"),
];

#[test]
fn the_component_names_the_file_that_defines_a_reexported_item() {
    let analyzer = Analyzer::answering(&[("crate::a::Thing", "src/b.rs")]);
    let (resolved, probes) = resolve_with(FACADE, "src/m.rs", Some(analyzer.clone()));
    assert_eq!(resolved[0], ("crate::a::Thing".to_string(), files(&["src/b.rs"])));
    assert!(
        probes.contains("src/b.rs"),
        "the answered target is a probe of the importer"
    );
    assert!(
        probes.contains("vendor/analysis.rs"),
        "a path the component read is a probe too"
    );
    let (built_in, _) = resolve(FACADE, "src/m.rs");
    assert_eq!(built_in[0], ("crate::a::Thing".to_string(), files(&["src/a.rs"])));
}

#[test]
fn a_miss_from_the_component_keeps_the_module_tree_answer() {
    let analyzer = Analyzer::answering(&[]);
    let (resolved, _) = resolve_with(FACADE, "src/m.rs", Some(analyzer));
    let (built_in, _) = resolve(FACADE, "src/m.rs");
    assert_eq!(resolved, built_in);
}

#[test]
fn the_component_is_not_asked_about_external_crates_or_globs() {
    let analyzer = Analyzer::answering(&[]);
    let (resolved, _) = resolve_with(FACADE, "src/m.rs", Some(analyzer.clone()));
    assert_eq!(analyzer.asked(), ["crate::a::Thing"]);
    assert!(resolved.contains(&("std::fmt".to_string(), ModuleTarget::External)));
}
