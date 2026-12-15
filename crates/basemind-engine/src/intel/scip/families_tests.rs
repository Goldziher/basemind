//! Cross-file fixtures for every SCIP indexer family (issues #812-#818): a hand-encoded index whose
//! symbols follow the indexer's scheme, a definition in one file and a use in another, and the exact
//! edge the ingest must produce.

use std::io::{self, Cursor, Read};
use std::sync::Arc;

use ahash::AHashMap;

use super::fixture::{Doc, def, encode_index, encode_metadata, file_uri, reference};
use super::ingest::{DocEdges, EdgeRole, IngestOptions, ScipEdge, SourceFile, SourceProvider, ingest};
use super::reader::ReadLimits;

/// A `(line, start column, end column)` span in a fixture file, all zero-based.
type Span = (i32, i32, i32);

struct Case {
    tool: &'static str,
    language: &'static str,
    symbol: &'static str,
    def_path: &'static str,
    def_source: &'static str,
    def_span: Span,
    use_path: &'static str,
    use_source: &'static str,
    use_span: Span,
}

const CASES: &[Case] = &[
    Case {
        tool: "scip-go",
        language: "go",
        symbol: "scip-go gomod example.com/m v1 a/Foo().",
        def_path: "a/a.go",
        def_source: "package a\n\nfunc Foo() {}\n",
        def_span: (2, 5, 8),
        use_path: "b/b.go",
        use_source: "package b\n\nfunc Bar() { a.Foo() }\n",
        use_span: (2, 15, 18),
    },
    Case {
        tool: "scip-clang",
        language: "cpp",
        symbol: "cxx . . $ Counter#inc().",
        def_path: "include/counter.h",
        def_source: "struct Counter {\n  void inc();\n};\n",
        def_span: (1, 7, 10),
        use_path: "src/main.cc",
        use_source: "void run(Counter c) {\n  c.inc();\n}\n",
        use_span: (1, 4, 7),
    },
    Case {
        tool: "scip-java",
        language: "java",
        symbol: "semanticdb maven com.example 1.0 Util#helper().",
        def_path: "src/Util.java",
        def_source: "class Util {\n  static int helper() { return 1; }\n}\n",
        def_span: (1, 13, 19),
        use_path: "src/App.java",
        use_source: "class App {\n  int x = Util.helper();\n}\n",
        use_span: (1, 15, 21),
    },
    Case {
        tool: "scip-dotnet",
        language: "csharp",
        symbol: "scip-dotnet nuget demo 1.0 Demo/Util#Helper().",
        def_path: "Util.cs",
        def_source: "class Util {\n  public static int Helper() => 1;\n}\n",
        def_span: (1, 20, 26),
        use_path: "App.cs",
        use_source: "class App {\n  int x = Util.Helper();\n}\n",
        use_span: (1, 15, 21),
    },
    Case {
        tool: "scip-ruby",
        language: "ruby",
        symbol: "scip-ruby gem demo 1.0 Util#helper().",
        def_path: "lib/util.rb",
        def_source: "class Util\n  def helper; end\nend\n",
        def_span: (1, 6, 12),
        use_path: "lib/app.rb",
        use_source: "Util.new.helper\n",
        use_span: (0, 9, 15),
    },
    Case {
        tool: "scip-dart",
        language: "dart",
        symbol: "scip-dart pub demo 1.0 lib/helper().",
        def_path: "lib/a.dart",
        def_source: "int helper() => 1;\n",
        def_span: (0, 4, 10),
        use_path: "lib/b.dart",
        use_source: "void main() {\n  helper();\n}\n",
        use_span: (1, 2, 8),
    },
    Case {
        tool: "scip-python",
        language: "python",
        symbol: "scip-python python demo 0.1 `a`/helper().",
        def_path: "a.py",
        def_source: "def helper():\n    return 1\n",
        def_span: (0, 4, 10),
        use_path: "b.py",
        use_source: "from a import helper\nhelper()\n",
        use_span: (1, 0, 6),
    },
];

struct Repo {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    languages: AHashMap<String, String>,
}

impl Repo {
    fn of(case: &Case) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let mut languages = AHashMap::new();
        for (path, source) in [(case.def_path, case.def_source), (case.use_path, case.use_source)] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
            std::fs::write(target, source).expect("write");
            languages.insert(path.to_string(), case.language.to_string());
        }
        Self {
            _dir: dir,
            root,
            languages,
        }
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

fn byte_offset(source: &str, line: i32, column: i32) -> u32 {
    let before: usize = source
        .split_inclusive('\n')
        .take(usize::try_from(line).expect("line"))
        .map(str::len)
        .sum();
    u32::try_from(before).expect("offset") + u32::try_from(column).expect("column")
}

fn run(repo: &Repo, tool: &str, docs: &[Doc]) -> (super::ingest::IngestReport, Vec<(String, Vec<ScipEdge>)>) {
    let index = encode_index(Some(encode_metadata(tool, &file_uri(&repo.root))), docs);
    let open = move || -> io::Result<Box<dyn Read>> { Ok(Box::new(Cursor::new(index.clone()))) };
    let options = IngestOptions {
        root: &repo.root,
        languages: &[],
        index_modified: None,
        limits: ReadLimits {
            max_index_bytes: 1 << 24,
            max_document_bytes: 1 << 20,
        },
        deadline: None,
    };
    let mut emitted = Vec::new();
    let report = ingest(&open, &options, repo, &mut |doc: DocEdges<'_>| {
        emitted.push((doc.path.to_string(), doc.edges));
    })
    .expect("ingest");
    (report, emitted)
}

fn docs_of(case: &Case) -> Vec<Doc> {
    let (def_line, def_start, def_end) = case.def_span;
    let (use_line, use_start, use_end) = case.use_span;
    vec![
        Doc::new(case.def_path, vec![def(def_line, def_start, def_end, case.symbol)])
            .with_language(case.language)
            .with_text(case.def_source),
        Doc::new(
            case.use_path,
            vec![reference(use_line, use_start, use_end, case.symbol)],
        )
        .with_language(case.language)
        .with_text(case.use_source),
    ]
}

#[test]
fn each_family_binds_a_cross_file_use_to_its_definition_span() {
    for case in CASES {
        let repo = Repo::of(case);
        let (report, emitted) = run(&repo, case.tool, &docs_of(case));
        assert_eq!(report.tool_name, case.tool, "{}", case.tool);
        assert_eq!(report.edges, 1, "{}", case.tool);
        assert_eq!(report.dropped_uses, 0, "{}", case.tool);
        let expected = ScipEdge {
            use_start: byte_offset(case.use_source, case.use_span.0, case.use_span.1),
            use_end: byte_offset(case.use_source, case.use_span.0, case.use_span.2),
            def_path: Arc::from(case.def_path),
            def_start: byte_offset(case.def_source, case.def_span.0, case.def_span.1),
            def_end: byte_offset(case.def_source, case.def_span.0, case.def_span.2),
            role: EdgeRole::Read,
        };
        let uses = &emitted
            .iter()
            .find(|(path, _)| path == case.use_path)
            .expect("use document")
            .1;
        assert_eq!(uses, &[expected], "{}", case.tool);
        let defs = &emitted
            .iter()
            .find(|(path, _)| path == case.def_path)
            .expect("def document")
            .1;
        assert!(defs.is_empty(), "{}", case.tool);
    }
}
