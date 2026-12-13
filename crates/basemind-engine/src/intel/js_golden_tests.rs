//! Golden-edge suite for the oxc JS/TS engine.
//!
//! A fixture is a source file under `tests/fixtures/intel/js/` or `tests/fixtures/intel/ts/` whose
//! comments assert what a reference binds to, in the format the stack-graph fixtures use: the
//! comment `// ^ defined: 3, 7` sits on the line after the source line it speaks about, with the
//! caret under a character of the reference, and the numbers are the 1-based lines of the
//! definitions it resolves to. An empty list asserts that the position has no edge, which is how
//! the known gaps (member access, property keys, dynamic imports) are pinned.
//!
//! The suite is the gate for an oxc bump: every assertion must hold, with no tolerance. Besides the
//! intra-file edges it pins the import, export and re-export facts of the fixtures the cross-file
//! join consumes, and resolves the `tsconfig` `paths` and workspace-package fixtures through the
//! specifier resolver.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;
use crate::intel::model::ImportEdge;
use crate::intel::resolver::{ProbeSet, SpecifierResolver};

/// Fixtures root, relative to this crate.
const FIXTURES: &str = "../../tests/fixtures/intel";

/// The fixture files each language directory holds; a file added without an entry here, or one
/// dropped, fails [`every_fixture_file_is_listed`].
const JS_FIXTURES: [&str; 6] = [
    "destructuring.js",
    "hoisting.js",
    "imports.js",
    "jsx.jsx",
    "require.js",
    "shadowing.js",
];
const TS_FIXTURES: [&str; 3] = ["barrel.ts", "class_members.ts", "types.ts"];

/// One `^ defined:` assertion.
#[derive(Debug)]
struct Assertion {
    /// 1-based line of the source line the assertion speaks about.
    target_line: usize,
    /// 0-based byte column of the caret.
    column: usize,
    /// 1-based line of the assertion itself, for the failure message.
    at_line: usize,
    /// The lines of the definitions the reference resolves to.
    expected: BTreeSet<usize>,
}

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURES)
}

fn fixture(language_dir: &str, name: &str) -> (PathBuf, String) {
    let path = fixtures_root().join(language_dir).join(name);
    let source = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
    (path, source)
}

/// The caret column and expected definition lines of the `defined:` assertion on `line`, if it is one.
fn parse_assertion(line: &str) -> Option<(usize, BTreeSet<usize>)> {
    let trimmed = line.trim_start();
    let body = trimmed.strip_prefix("//")?;
    let caret = body.find('^')?;
    if !body[..caret].trim().is_empty() {
        return None;
    }
    let list = body[caret..].trim_start_matches('^').trim().strip_prefix("defined:")?;
    let expected = list
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| {
            item.parse::<usize>()
                .unwrap_or_else(|_| panic!("bad line number {item:?} in {line:?}"))
        })
        .collect();
    Some(((line.len() - trimmed.len()) + 2 + caret, expected))
}

/// Every assertion in `source`, each tied to the last line before it that is not an assertion.
fn parse_assertions(source: &str) -> Vec<Assertion> {
    let mut target_line = 0;
    let mut out = Vec::new();
    for (index, line) in source.lines().enumerate() {
        match parse_assertion(line) {
            Some((column, expected)) => {
                assert!(target_line > 0, "assertion on line {} has no source line", index + 1);
                out.push(Assertion {
                    target_line,
                    column,
                    at_line: index + 1,
                    expected,
                });
            }
            None => target_line = index + 1,
        }
    }
    out
}

/// The 1-based line of byte offset `byte` in `source`.
fn line_of(source: &str, byte: u32) -> usize {
    source.as_bytes()[..byte as usize]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// The byte offset of 0-based `column` on 1-based `line` of `source`.
fn byte_at(source: &str, line: usize, column: usize) -> u32 {
    let start: usize = source.split_inclusive('\n').take(line - 1).map(str::len).sum();
    (start + column) as u32
}

/// The lines of the definitions the reference at `byte` binds to.
fn definitions_at(analysis: &JsAnalysis, source: &str, byte: u32) -> BTreeSet<usize> {
    analysis
        .resolved
        .iter()
        .filter(|edge| (edge.use_start..edge.use_end).contains(&byte))
        .map(|edge| line_of(source, edge.def_start))
        .collect()
}

/// Analyze `source` as `name` and return every assertion that does not hold, as a message each.
fn violations(name: &str, source: &str, source_type: SourceType) -> Vec<String> {
    let analysis = analyze(source, source_type);
    let mut failures = Vec::new();
    if analysis.had_errors {
        failures.push(format!("{name}: oxc reported parse errors"));
    }
    for assertion in parse_assertions(source) {
        let byte = byte_at(source, assertion.target_line, assertion.column);
        let found = definitions_at(&analysis, source, byte);
        if found != assertion.expected {
            failures.push(format!(
                "{name}:{} (line {}, column {}): expected definitions {:?}, found {:?}",
                assertion.at_line, assertion.target_line, assertion.column, assertion.expected, found
            ));
        }
    }
    failures
}

fn check_fixture(language_dir: &str, name: &str) -> usize {
    let (path, source) = fixture(language_dir, name);
    let source_type = source_type_for_path(&path).unwrap_or_else(|| panic!("{name} is not a JS/TS path"));
    let failures = violations(name, &source, source_type);
    assert!(failures.is_empty(), "golden edges broke:\n{}", failures.join("\n"));
    parse_assertions(&source).len()
}

#[test]
fn every_golden_edge_in_the_js_fixtures_holds() {
    let asserted: Vec<usize> = JS_FIXTURES.iter().map(|name| check_fixture("js", name)).collect();
    assert_eq!(asserted, [14, 6, 5, 4, 5, 8], "assertions per JS fixture");
}

#[test]
fn every_golden_edge_in_the_ts_fixtures_holds() {
    let asserted: Vec<usize> = TS_FIXTURES.iter().map(|name| check_fixture("ts", name)).collect();
    assert_eq!(asserted, [0, 4, 2], "assertions per TS fixture");
}

#[test]
fn every_fixture_file_is_listed() {
    for (dir, listed) in [("js", &JS_FIXTURES[..]), ("ts", &TS_FIXTURES[..])] {
        let mut on_disk: Vec<String> = fs::read_dir(fixtures_root().join(dir))
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        on_disk.sort_unstable();
        assert_eq!(on_disk, listed, "fixture files under {dir}/");
    }
}

#[test]
fn a_wrong_assertion_is_reported() {
    let source = "const a = 1;\nconst b = a;\n//        ^ defined: 2\n";
    let failures = violations("inline.js", source, SourceType::mjs());
    assert_eq!(
        failures,
        ["inline.js:3 (line 2, column 10): expected definitions {2}, found {1}"]
    );
}

#[test]
fn a_missing_edge_is_reported() {
    let source = "const a = 1;\nconst b = a;\n//        ^ defined:\n";
    assert_eq!(
        violations("inline.js", source, SourceType::mjs()),
        ["inline.js:3 (line 2, column 10): expected definitions {}, found {1}"]
    );
}

fn render_imports(analysis: &JsAnalysis) -> Vec<String> {
    let mut imports: Vec<&JsImport> = analysis.imports.iter().collect();
    imports.sort_by_key(|import| import.local_start);
    imports
        .iter()
        .map(|import| {
            let type_only = if import.is_type { " type" } else { "" };
            if import.module_only {
                return format!("{} (module-only){type_only}", import.specifier);
            }
            let imported = import.imported.as_deref().unwrap_or("default");
            format!("{} <- {}:{imported}{type_only}", import.local, import.specifier)
        })
        .collect()
}

fn render_reexports(analysis: &JsAnalysis) -> Vec<String> {
    analysis
        .reexports
        .iter()
        .map(|edge| {
            let type_only = if edge.is_type { " type" } else { "" };
            match &edge.named {
                Some(named) => format!("{} {} as {}{type_only}", edge.specifier, named.imported, named.exported),
                None => format!("{} *{type_only}", edge.specifier),
            }
        })
        .collect()
}

fn export_names(analysis: &JsAnalysis) -> Vec<&str> {
    let mut names: Vec<&str> = analysis.exports.iter().map(|export| export.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn analyze_fixture(language_dir: &str, name: &str) -> JsAnalysis {
    let (path, source) = fixture(language_dir, name);
    analyze(&source, source_type_for_path(&path).unwrap())
}

#[test]
fn import_forms_bind_their_local_name_or_are_file_edges() {
    assert_eq!(
        render_imports(&analyze_fixture("js", "imports.js")),
        [
            "def <- ./mod:default",
            "named <- ./mod:named",
            "alias <- ./mod:other",
            "./ns (module-only)",
            "./side-effect (module-only)",
        ]
    );
}

#[test]
fn only_literal_global_require_calls_are_file_edges() {
    let analysis = analyze_fixture("js", "require.js");
    assert_eq!(
        render_imports(&analysis),
        ["fs (module-only)", "./local (module-only)"],
        "a local `require` and a dynamic `import()` are no file edge"
    );
    assert!(analysis.exports.is_empty());
}

#[test]
fn type_only_imports_are_flagged_so_the_join_emits_no_runtime_edge() {
    let analysis = analyze_fixture("ts", "types.ts");
    assert_eq!(
        render_imports(&analysis),
        [
            "Shape <- ./shape:Shape type",
            "Size <- ./geometry:Size type",
            "area <- ./geometry:area",
            "Palette <- ./palette:default type",
        ]
    );
    assert_eq!(export_names(&analysis), ["compute"]);
}

#[test]
fn a_barrel_forwards_names_without_exporting_them() {
    let analysis = analyze_fixture("ts", "barrel.ts");
    assert_eq!(
        render_reexports(&analysis),
        [
            "./button Button as PrimaryButton",
            "./card Card as Card",
            "./theme Theme as Theme type",
            "./models *",
            "./helpers *",
        ]
    );
    assert_eq!(export_names(&analysis), ["VERSION", "make"]);
    assert_eq!(
        render_imports(&analysis),
        [
            "./models (module-only)",
            "./helpers (module-only)",
            "./button (module-only)",
            "./card (module-only)",
            "./theme (module-only) type",
        ]
    );
}

fn edge(specifier: &str) -> ImportEdge {
    ImportEdge {
        local: "x".to_string(),
        specifier: specifier.to_string(),
        imported: Some("x".to_string()),
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

/// The repo-relative file `specifier` resolves to from `importer` under the fixture `name`.
fn resolve_in_fixture(name: &str, importer: &str, specifier: &str) -> Option<String> {
    let root = fs::canonicalize(fixtures_root().join("ts").join(name)).unwrap();
    let resolver = SpecifierResolver::for_language("typescript").unwrap();
    resolver.begin_importer();
    let mut probes = ProbeSet::default();
    resolver
        .resolve(&root, importer, &edge(specifier), &mut probes)
        .and_then(|rel| rel.as_str().map(str::to_string))
}

#[test]
fn tsconfig_paths_aliases_resolve_to_their_files() {
    for (specifier, target) in [
        ("@lib", Some("src/lib/index.ts")),
        ("@lib/util", Some("src/lib/util.ts")),
        ("./sibling", Some("src/app/sibling.ts")),
        ("@lib/absent", None),
    ] {
        assert_eq!(
            resolve_in_fixture("paths", "src/app/main.ts", specifier).as_deref(),
            target,
            "{specifier}"
        );
    }
}

#[test]
fn workspace_packages_resolve_without_node_modules() {
    for (specifier, target) in [
        ("@acme/lib", Some("packages/lib/src/index.ts")),
        ("@acme/lib/format", Some("packages/lib/src/format.ts")),
        ("@acme/missing", None),
    ] {
        assert_eq!(
            resolve_in_fixture("workspace", "packages/app/src/main.ts", specifier).as_deref(),
            target,
            "{specifier}"
        );
    }
}
