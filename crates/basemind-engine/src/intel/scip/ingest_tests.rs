use std::io::Cursor;
use std::path::PathBuf;

use super::super::fixture::{Doc, Occ, def, encode_index, encode_metadata, file_uri, reference};
use super::super::proto::ROLE_IMPORT;
use super::*;

const FOO: &str = "scip-go gomod m v1 a/Foo().";
const A_GO: &str = "package a\n\nfunc Foo() {}\n";
const B_GO: &str = "package b\n\nfunc Bar() { a.Foo() }\n";
/// `Foo` in `A_GO`: line 2 starts at byte 11, column 5.
const FOO_DEF: (u32, u32) = (16, 19);
/// `Foo` in `B_GO`: line 2 starts at byte 11, column 15.
const FOO_USE: (u32, u32) = (26, 29);

struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    languages: AHashMap<String, String>,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        Self::in_language("go", files)
    }

    fn in_language(language: &str, files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let mut languages = AHashMap::new();
        for (path, content) in files {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
            std::fs::write(target, content).expect("write");
            languages.insert((*path).to_string(), language.to_string());
        }
        Self {
            _dir: dir,
            root,
            languages,
        }
    }

    fn index(&self, docs: &[Doc]) -> Vec<u8> {
        self.index_by("scip-go", docs)
    }

    fn index_by(&self, tool: &str, docs: &[Doc]) -> Vec<u8> {
        encode_index(Some(encode_metadata(tool, &file_uri(&self.root))), docs)
    }
}

impl SourceProvider for Repo {
    fn language(&self, rel: &str) -> Option<String> {
        self.languages.get(rel).cloned()
    }

    fn read(&self, rel: &str) -> Option<SourceFile> {
        let path = self.root.join(rel);
        let bytes = std::fs::read(&path).ok()?;
        let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        Some(SourceFile { bytes, modified })
    }
}

type Emitted = Vec<(String, Vec<ScipEdge>)>;

fn run_with(
    repo: &Repo,
    index: Vec<u8>,
    languages: &[String],
    deadline: Option<Instant>,
) -> (Result<IngestReport, IngestError>, Emitted) {
    let open = move || -> io::Result<Box<dyn Read>> { Ok(Box::new(Cursor::new(index.clone()))) };
    let options = IngestOptions {
        root: &repo.root,
        languages,
        index_modified: None,
        limits: ReadLimits {
            max_index_bytes: 1 << 24,
            max_document_bytes: 1 << 20,
        },
        deadline,
    };
    let mut emitted: Emitted = Vec::new();
    let result = ingest(&open, &options, repo, &mut |doc| {
        emitted.push((doc.path.to_string(), doc.edges));
    });
    (result, emitted)
}

fn run(repo: &Repo, index: Vec<u8>) -> (IngestReport, Emitted) {
    let (result, emitted) = run_with(repo, index, &[], None);
    (result.expect("ingest"), emitted)
}

fn edges_of<'a>(emitted: &'a Emitted, path: &str) -> &'a [ScipEdge] {
    &emitted.iter().find(|(doc, _)| doc == path).expect("document emitted").1
}

fn two_files() -> Repo {
    Repo::new(&[("a.go", A_GO), ("b.go", B_GO)])
}

fn two_docs() -> Vec<Doc> {
    vec![
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
        Doc::new("b.go", vec![reference(2, 15, 18, FOO)]).with_text(B_GO),
    ]
}

#[test]
fn a_reference_in_another_document_binds_to_the_definition_with_its_byte_spans() {
    let repo = two_files();
    let (report, emitted) = run(&repo, repo.index(&two_docs()));
    assert_eq!(
        edges_of(&emitted, "b.go"),
        [ScipEdge {
            use_start: FOO_USE.0,
            use_end: FOO_USE.1,
            def_path: Arc::from("a.go"),
            def_start: FOO_DEF.0,
            def_end: FOO_DEF.1,
            role: EdgeRole::Read,
        }]
    );
    assert!(edges_of(&emitted, "a.go").is_empty());
    assert_eq!(report.edges, 1);
    assert_eq!(report.documents, 2);
    assert_eq!(report.fresh_by_text, 2);
    assert_eq!(report.definitions, 1);
    assert_eq!(report.symbols, 1);
    assert!(report.heap_bytes > 0);
    assert_eq!(report.tool_name, "scip-go");
    assert_eq!(report.languages["go"], LanguageCoverage { fresh: 2, stale: 0 });
}

#[test]
fn a_reference_in_the_defining_document_is_an_intra_document_edge() {
    let source = "a\u{1F600} Foo\nFoo\n";
    let repo = Repo::new(&[("a.go", source)]);
    let doc = Doc::new("a.go", vec![def(0, 4, 7, FOO), reference(1, 0, 3, FOO)])
        .with_text(source)
        .with_encoding(2);
    let (_, emitted) = run(&repo, repo.index(&[doc]));
    let edges = edges_of(&emitted, "a.go");
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].use_start, edges[0].use_end), (10, 13));
    assert_eq!((edges[0].def_start, edges[0].def_end), (6, 9));
    assert_eq!(&*edges[0].def_path, "a.go");
}

#[test]
fn a_definition_never_binds_to_itself() {
    let repo = Repo::new(&[("a.go", A_GO)]);
    let doc = Doc::new("a.go", vec![def(2, 5, 8, FOO), reference(2, 5, 8, FOO)]).with_text(A_GO);
    let (_, emitted) = run(&repo, repo.index(&[doc]));
    assert!(edges_of(&emitted, "a.go").is_empty());
}

#[test]
fn a_symbol_defined_at_several_sites_binds_to_every_site() {
    let repo = Repo::new(&[("a.go", A_GO), ("c.go", A_GO), ("b.go", B_GO)]);
    let docs = vec![
        Doc::new("c.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
        Doc::new("b.go", vec![reference(2, 15, 18, FOO)]).with_text(B_GO),
    ];
    let (report, emitted) = run(&repo, repo.index(&docs));
    let targets: Vec<&str> = edges_of(&emitted, "b.go").iter().map(|edge| &*edge.def_path).collect();
    assert_eq!(targets, vec!["a.go", "c.go"]);
    assert_eq!(report.edges, 2);
}

#[test]
fn document_local_symbols_bind_only_inside_their_document() {
    let d = "let x\nx\n";
    let repo = Repo::new(&[("d.go", d), ("e.go", "x\n")]);
    let docs = vec![
        Doc::new("d.go", vec![def(0, 4, 5, "local 1"), reference(1, 0, 1, "local 1")]).with_text(d),
        Doc::new("e.go", vec![reference(0, 0, 1, "local 1")]).with_text("x\n"),
    ];
    let (report, emitted) = run(&repo, repo.index(&docs));
    let edges = edges_of(&emitted, "d.go");
    assert_eq!(edges.len(), 1);
    assert_eq!((edges[0].use_start, edges[0].def_start), (6, 4));
    assert!(edges_of(&emitted, "e.go").is_empty());
    assert_eq!(report.external_uses, 0, "an unbound local is not an external symbol");
}

#[test]
fn a_symbol_defined_outside_the_indexed_files_is_external_and_yields_no_edge() {
    let repo = two_files();
    let docs = vec![Doc::new("b.go", vec![reference(2, 15, 18, FOO)]).with_text(B_GO)];
    let (report, emitted) = run(&repo, repo.index(&docs));
    assert!(edges_of(&emitted, "b.go").is_empty());
    assert_eq!(report.external_uses, 1);
}

#[test]
fn an_import_occurrence_keeps_its_role() {
    let repo = two_files();
    let mut import: Occ = reference(2, 15, 18, FOO);
    import.roles = ROLE_IMPORT;
    let docs = vec![
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
        Doc::new("b.go", vec![import]).with_text(B_GO),
    ];
    let (_, emitted) = run(&repo, repo.index(&docs));
    assert_eq!(edges_of(&emitted, "b.go")[0].role, EdgeRole::Import);
}

#[test]
fn a_file_edited_after_indexing_loses_its_edges_and_nothing_points_into_it() {
    let repo = two_files();
    let index = repo.index(&two_docs());
    // The definition file moves its function down a line after the index was built.
    std::fs::write(repo.root.join("a.go"), "package a\n\n// moved\nfunc Foo() {}\n").expect("edit");
    let (report, emitted) = run(&repo, index);
    assert_eq!(report.stale["text_differs"], 1);
    assert_eq!(report.stale_paths, vec!["a.go".to_string()]);
    assert_eq!(report.languages["go"], LanguageCoverage { fresh: 1, stale: 1 });
    assert!(
        emitted.iter().all(|(path, _)| path != "a.go"),
        "a stale document emits nothing"
    );
    assert!(
        edges_of(&emitted, "b.go").is_empty(),
        "no edge into a stale document's definitions"
    );
}

#[test]
fn a_stale_using_file_keeps_the_edges_of_its_fresh_neighbours() {
    let repo = two_files();
    let index = repo.index(&two_docs());
    std::fs::write(
        repo.root.join("b.go"),
        "package b\n\n// moved\nfunc Bar() { a.Foo() }\n",
    )
    .expect("edit");
    let (_, emitted) = run(&repo, index);
    assert!(emitted.iter().all(|(path, _)| path != "b.go"));
    assert!(edges_of(&emitted, "a.go").is_empty());
}

#[test]
fn without_recorded_text_a_moved_definition_is_caught_by_the_sample() {
    let repo = two_files();
    let docs = vec![
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]),
        Doc::new("b.go", vec![reference(2, 15, 18, FOO)]),
    ];
    let index = repo.index(&docs);
    let (fresh_report, fresh_emitted) = run(&repo, index.clone());
    assert_eq!(fresh_report.fresh_by_sample, 2);
    assert_eq!(edges_of(&fresh_emitted, "b.go").len(), 1);

    std::fs::write(repo.root.join("a.go"), "package a\n\n// moved\nfunc Foo() {}\n").expect("edit");
    let (stale_report, stale_emitted) = run(&repo, index);
    assert_eq!(stale_report.stale["sample_mismatch"], 1);
    assert!(edges_of(&stale_emitted, "b.go").is_empty());
}

#[test]
fn without_recorded_text_a_reference_that_no_longer_spells_the_name_is_left_to_the_engines() {
    let repo = two_files();
    let docs = vec![
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]),
        Doc::new("b.go", vec![reference(2, 0, 3, FOO)]),
    ];
    let (report, emitted) = run(&repo, repo.index(&docs));
    assert!(edges_of(&emitted, "b.go").is_empty());
    assert_eq!(report.dropped_uses, 1);
}

#[test]
fn documents_outside_the_index_or_the_language_filter_or_the_repository_are_skipped() {
    let repo = Repo::new(&[("a.go", A_GO)]);
    let docs = vec![
        Doc::new("a.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
        Doc::new("not_indexed.go", Vec::new()),
        Doc::new("../escape.go", Vec::new()),
        Doc::new("/etc/passwd", Vec::new()),
    ];
    let (report, emitted) = run(&repo, repo.index(&docs));
    assert_eq!(emitted.len(), 1);
    assert_eq!(report.skipped_unindexed, 1);
    assert_eq!(report.skipped_unsafe_path, 2);

    let (result, filtered) = run_with(&repo, repo.index(&docs), &["python".to_string()], None);
    assert_eq!(result.expect("ingest").skipped_language, 1);
    assert!(filtered.is_empty());
}

#[test]
fn a_duplicated_document_path_is_used_once() {
    let repo = two_files();
    let mut docs = two_docs();
    docs.push(docs[1].clone());
    let (report, emitted) = run(&repo, repo.index(&docs));
    assert_eq!(emitted.iter().filter(|(path, _)| path == "b.go").count(), 1);
    assert_eq!(report.skipped_duplicate, 1);
}

#[test]
fn an_index_whose_project_root_is_outside_the_repository_is_refused() {
    let repo = two_files();
    let other = tempfile::tempdir().expect("tempdir");
    let index = encode_index(Some(encode_metadata("scip-go", &file_uri(other.path()))), &two_docs());
    let (result, emitted) = run_with(&repo, index, &[], None);
    assert!(
        matches!(result, Err(IngestError::Root(RootError::Outside { .. }))),
        "{result:?}"
    );
    assert!(emitted.is_empty());
}

#[test]
fn an_index_without_a_known_tool_is_refused() {
    let repo = two_files();
    let index = encode_index(Some(encode_metadata("", &file_uri(&repo.root))), &two_docs());
    let (result, _) = run_with(&repo, index, &[], None);
    assert!(
        matches!(result, Err(IngestError::Read(ReadError::UnknownTool))),
        "{result:?}"
    );
}

#[test]
fn an_expired_deadline_emits_nothing_and_says_so() {
    let repo = two_files();
    let (result, emitted) = run_with(&repo, repo.index(&two_docs()), &[], Some(Instant::now()));
    let report = result.expect("ingest");
    assert!(report.timed_out);
    assert!(emitted.is_empty());
}

#[test]
fn a_subdirectory_project_root_prefixes_document_paths() {
    let repo = Repo::new(&[("svc/a.go", A_GO), ("svc/b.go", B_GO)]);
    let root = repo.root.join("svc");
    let docs = two_docs();
    let index = encode_index(Some(encode_metadata("scip-go", &file_uri(&root))), &docs);
    let (_, emitted) = run(&repo, index);
    let edges = edges_of(&emitted, "svc/b.go");
    assert_eq!(&*edges[0].def_path, "svc/a.go");
}

#[test]
fn an_oversized_index_is_a_read_error_not_a_partial_ingest() {
    let repo = two_files();
    let index = repo.index(&two_docs());
    let open = move || -> io::Result<Box<dyn Read>> { Ok(Box::new(Cursor::new(index.clone()))) };
    let options = IngestOptions {
        root: &repo.root,
        languages: &[],
        index_modified: None,
        limits: ReadLimits {
            max_index_bytes: 16,
            max_document_bytes: 1 << 20,
        },
        deadline: None,
    };
    let result = ingest(&open, &options, &repo, &mut |_| {});
    assert!(
        matches!(result, Err(IngestError::Read(ReadError::IndexTooLarge(16)))),
        "{result:?}"
    );
}

/// One indexer's spelling exemption, checked through the sampled (no recorded text) path.
struct Unspelled {
    tool: &'static str,
    language: &'static str,
    path: &'static str,
    source: &'static str,
    symbol: &'static str,
    /// (line, start column, end column) of the definition and of the use.
    definition: (i32, i32, i32),
    usage: (i32, i32, i32),
}

const UNSPELLED: &[Unspelled] = &[
    Unspelled {
        tool: "scip-python",
        language: "python",
        path: "m.py",
        source: "class Foo:\n    def __init__(self): pass\n\nx = Foo()\n",
        symbol: "scip-python python pkg 1.0 m/Foo#__init__().",
        definition: (1, 8, 16),
        usage: (3, 4, 7),
    },
    Unspelled {
        tool: "scip-ruby",
        language: "ruby",
        path: "foo.rb",
        source: "class Foo\n  def initialize; end\nend\nFoo.new\n",
        symbol: "scip-ruby gem pkg 1 Foo#initialize().",
        definition: (1, 6, 16),
        usage: (3, 0, 7),
    },
    Unspelled {
        tool: "scip-java",
        language: "Scala",
        path: "Foo.scala",
        source: "object Foo { def apply(x: Int) = x }\nFoo(1)\n",
        symbol: "semanticdb maven g 1 Foo.apply().",
        definition: (0, 17, 22),
        usage: (1, 0, 3),
    },
    Unspelled {
        tool: "scip-java",
        language: "Kotlin",
        path: "Foo.kt",
        source: "class Foo { operator fun invoke() {} }\nfun run(f: Foo) { f() }\n",
        symbol: "semanticdb maven g 1 Foo#invoke().",
        definition: (0, 25, 31),
        usage: (1, 18, 19),
    },
    Unspelled {
        tool: "scip-clang",
        language: "cpp",
        path: "foo.cc",
        source: "struct Foo { Foo operator+(Foo o); };\nFoo c = a + b;\n",
        symbol: "cxx . . $ Foo#operator+().",
        definition: (0, 17, 26),
        usage: (1, 10, 11),
    },
    Unspelled {
        tool: "scip-dotnet",
        language: "csharp",
        path: "Foo.cs",
        source: "class Foo { public Foo() {} }\nvar x = new Foo();\n",
        symbol: "scip-dotnet nuget p 1 Ns/Foo#`.ctor`().",
        definition: (0, 19, 22),
        usage: (1, 12, 15),
    },
    Unspelled {
        tool: "scip-dart",
        language: "dart",
        path: "foo.dart",
        source: "class Foo { void call() {} }\nvoid main() { Foo()(); }\n",
        symbol: "scip-dart pub p 1 lib/Foo#call().",
        definition: (0, 17, 21),
        usage: (1, 19, 20),
    },
];

fn byte_offset(source: &str, line: i32, column: i32) -> u32 {
    let before: usize = source
        .split_inclusive('\n')
        .take(usize::try_from(line).expect("line"))
        .map(str::len)
        .sum();
    u32::try_from(before).expect("offset") + u32::try_from(column).expect("column")
}

#[test]
fn a_use_an_indexer_anchors_on_text_that_does_not_spell_the_name_still_binds() {
    for case in UNSPELLED {
        let repo = Repo::in_language(case.language, &[(case.path, case.source)]);
        let (line, start, end) = case.definition;
        let (use_line, use_start, use_end) = case.usage;
        let doc = Doc::new(
            case.path,
            vec![
                def(line, start, end, case.symbol),
                reference(use_line, use_start, use_end, case.symbol),
            ],
        )
        .with_language(case.language);
        let (report, emitted) = run(&repo, repo.index_by(case.tool, &[doc]));
        let label = format!("{} {}", case.tool, case.language);
        assert_eq!(report.fresh_by_sample, 1, "{label}");
        assert_eq!(report.dropped_uses, 0, "{label}");
        assert_eq!(
            edges_of(&emitted, case.path),
            [ScipEdge {
                use_start: byte_offset(case.source, use_line, use_start),
                use_end: byte_offset(case.source, use_line, use_end),
                def_path: Arc::from(case.path),
                def_start: byte_offset(case.source, line, start),
                def_end: byte_offset(case.source, line, end),
                role: EdgeRole::Read,
            }],
            "{label}"
        );
    }
}

#[test]
fn the_same_unspelled_use_under_an_indexer_without_the_exemption_is_dropped() {
    let case = &UNSPELLED[0];
    let symbol = "scip-go gomod m v1 m/Foo#__init__().";
    let repo = Repo::in_language(case.language, &[(case.path, case.source)]);
    let doc = Doc::new(case.path, vec![def(1, 8, 16, symbol), reference(3, 4, 7, symbol)]);
    let (report, emitted) = run(&repo, repo.index(&[doc]));
    assert!(edges_of(&emitted, case.path).is_empty());
    assert_eq!(report.dropped_uses, 1);
}
