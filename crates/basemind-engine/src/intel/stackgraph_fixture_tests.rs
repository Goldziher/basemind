//! Fixture regression tests for the stack-graph rulesets.
//!
//! A fixture is a source file under `tests/fixtures/tsg/<language>/` whose comments assert what a
//! reference binds to. The comment `// ^ defined: 3, 7` (`# ^ ...` in Python and Bash) sits on the
//! line after the source line it speaks about, with the caret under a character of the reference;
//! the numbers are the 1-based lines of the definitions it resolves to. An empty list asserts that
//! it resolves to nothing in the file.
//!
//! A comment of the form `--- path: name ---` starts a section for another file of a multi-file
//! fixture. The engine resolves one file at a time, so each section is resolved alone, with the
//! other sections blanked so that line numbers stay those of the fixture. For most languages its
//! assertions hold when every definition found is one the assertion lists, and a definition the
//! assertion lists in another section is not required: a single-file stitch cannot reach it.
//!
//! The HCL and Terraform fixtures have a join over the files of a directory
//! ([`crate::intel::module_terraform::directory_join`]), so their sections are joined the way the
//! scan joins files: the section paths place the files in directories, each section's unbound
//! references bind to the declarations of its siblings and to the modules its `module` blocks name,
//! and an assertion must then list exactly the definitions found in the file and across files.
//!
//! The Go fixtures have a join too ([`crate::intel::module_go::package_join`]): the section paths
//! place the files in packages, the module path of an import is `example.com/m`, and the join binds
//! each section's unbound references to the declarations of the files of its directory with its
//! package clause and, through its imports, to the exports of the files of the directory an import
//! names (a `_test.go` file is no target of an import). An assertion must list exactly the
//! definitions found in the file and across files.
//!
//! The Starlark and Bash fixtures are joined too, by [`script_join`]: a `load()` symbol binds to the
//! export of the file its label names, and an unbound shell command to a function of a script the
//! file sources, directly or through other scripts. As for Terraform, an assertion then lists every
//! definition found, the `load` statement of a loaded name included.
//!
//! The Java and Python fixtures are adapted from the stack-graphs test suites (MIT OR Apache-2.0)
//! through tsg_indexer; see `ATTRIBUTIONS.md`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use super::tests::grammar_unavailable;
use super::*;
use crate::intel::module_go::is_package_file;
use crate::intel::module_go::package_join::{self, GoFile};
use crate::intel::module_terraform::directory_join::{DeclaringFile, JoinedEdge, ModuleSource, bind, module_blocks};
use crate::intel::module_terraform::{is_module_file, source_dir};

#[path = "stackgraph_script_join_tests.rs"]
mod script_join;

/// The engine a fixture runs through, and where its fixtures live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    /// The stack-graph rulesets, under `tests/fixtures/tsg/<language>/`.
    Stackgraph,
    /// The tree-sitter `locals` queries, under `tests/fixtures/locals/<language>/`.
    Locals,
}

impl Engine {
    /// The fixtures root, relative to this crate.
    fn fixtures(self) -> &'static str {
        match self {
            Self::Stackgraph => "../../tests/fixtures/tsg",
            Self::Locals => "../../tests/fixtures/locals",
        }
    }
}

/// Resolve `source` as `lang` with `engine`. The `locals` engine binds a definition's own
/// identifier to itself; those self edges say nothing an assertion could check, so they are dropped.
fn resolve_with(engine: Engine, lang: LangId, source: &[u8]) -> Option<FileResolvedRefs> {
    match engine {
        Engine::Stackgraph => resolve_stackgraph(lang, source),
        Engine::Locals => {
            let mut refs = crate::intel::resolve::resolve_via_locals(lang, source);
            if refs.engine != Some(ResolveEngine::Locals) {
                return None;
            }
            refs.intra.retain(|edge| edge.use_start != edge.def_start);
            Some(refs)
        }
    }
}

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

/// Parse the `defined:` assertion on `line`: the caret column and the expected definition lines.
fn parse_assertion(line: &str) -> Option<(usize, BTreeSet<usize>)> {
    let trimmed = line.trim_start();
    let body = trimmed.strip_prefix("//").or_else(|| trimmed.strip_prefix('#'))?;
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
    let column = (line.len() - trimmed.len()) + (trimmed.len() - body.len()) + caret;
    Some((column, expected))
}

/// Every assertion in `src`, each tied to the last line before it that is not an assertion.
fn parse_assertions(src: &str) -> Vec<Assertion> {
    let mut target_line = 0;
    let mut out = Vec::new();
    for (index, line) in src.lines().enumerate() {
        match parse_assertion(line) {
            Some((column, expected)) => {
                assert!(
                    target_line > 0,
                    "assertion on line {} has no source line above it",
                    index + 1
                );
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

/// True for the `--- path: name ---` line that starts a section of a multi-file fixture.
fn is_section_header(line: &str) -> bool {
    let trimmed = line.trim_start();
    (trimmed.starts_with("/*") || trimmed.starts_with('#') || trimmed.starts_with("//"))
        && trimmed.contains("---")
        && trimmed.contains("path:")
}

/// The 1-based inclusive line ranges of the files a fixture holds: one range for a plain fixture,
/// one per `--- path ---` header otherwise.
fn sections(src: &str) -> Vec<(usize, usize)> {
    let total = src.lines().count();
    let starts: Vec<usize> = src
        .lines()
        .enumerate()
        .filter(|(_, line)| is_section_header(line))
        .map(|(index, _)| index + 1)
        .collect();
    if starts.is_empty() {
        return vec![(1, total)];
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, &start)| (start, starts.get(index + 1).map_or(total, |next| next - 1)))
        .collect()
}

/// `src` with every line outside `range` blanked, so a section parses alone at its own line numbers.
fn mask_outside(src: &str, range: (usize, usize)) -> String {
    let mut masked = String::with_capacity(src.len());
    for (index, line) in src.lines().enumerate() {
        if (range.0..=range.1).contains(&(index + 1)) {
            masked.push_str(line);
        }
        masked.push('\n');
    }
    masked
}

/// The 1-based line of byte offset `byte` in `src`.
fn line_of(src: &str, byte: u32) -> usize {
    src.as_bytes()[..byte as usize].iter().filter(|&&b| b == b'\n').count() + 1
}

/// The byte offset of 0-based `column` on 1-based `line` of `src`.
fn byte_at(src: &str, line: usize, column: usize) -> u32 {
    let start: usize = src.split_inclusive('\n').take(line - 1).map(str::len).sum();
    (start + column) as u32
}

/// One section of a fixture, resolved alone.
struct Resolved {
    range: (usize, usize),
    /// The `path:` of the section's header, or empty for a fixture of one file.
    path: String,
    masked: String,
    refs: FileResolvedRefs,
}

/// One reference a join bound across files: its span in its section and the line of the definition.
struct Joined {
    section: usize,
    start: u32,
    end: u32,
    def_line: usize,
}

/// The `path:` named by the header on 1-based line `line`.
fn section_path(src: &str, line: usize) -> String {
    src.lines()
        .nth(line - 1)
        .and_then(|header| header.split_once("path:"))
        .and_then(|(_, rest)| rest.split("---").next())
        .map_or_else(String::new, |path| path.trim().to_string())
}

/// Whether the sections of a multi-file fixture of `lang` are joined across files.
fn joins_across_files(lang: LangId) -> bool {
    matches!(lang, "hcl" | "terraform" | "go" | "starlark" | "bash")
}

/// The module path the imports of a Go fixture are written under.
const GO_MODULE: &str = "example.com/m";

/// The module directory of `path`.
fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Bind the unbound references of every section through the join of its language.
fn join_sections(lang: LangId, resolved: &[Resolved]) -> Vec<Joined> {
    if lang == "go" {
        join_go_sections(resolved)
    } else if matches!(lang, "starlark" | "bash") {
        script_join::join_sections(lang, resolved)
    } else {
        join_module_sections(lang, resolved)
    }
}

/// The section a join edge points into, as the `Joined` of the reference at `start..end` in `section`.
fn joined_edge(resolved: &[Resolved], section: usize, (start, end): (u32, u32), edge: &JoinedEdge) -> Joined {
    let target = resolved
        .iter()
        .find(|other| other.path == edge.def)
        .unwrap_or_else(|| panic!("a join edge names the section {}", edge.def));
    Joined {
        section,
        start,
        end,
        def_line: line_of(&target.masked, edge.def_start),
    }
}

/// Bind the unbound references of every Go section through the package join.
fn join_go_sections(resolved: &[Resolved]) -> Vec<Joined> {
    let files: Vec<Arc<GoFile>> = resolved
        .iter()
        .filter(|section| section.path.ends_with(".go"))
        .map(|section| {
            Arc::new(GoFile {
                declaring: DeclaringFile {
                    path: section.path.clone(),
                    exports: section.refs.exports.clone(),
                },
                package: section.refs.package.clone(),
            })
        })
        .collect();
    let mut joined = Vec::new();
    for (index, section) in resolved.iter().enumerate() {
        let dir = directory_of(&section.path);
        let siblings: Vec<Arc<GoFile>> = files
            .iter()
            .filter(|file| directory_of(&file.declaring.path) == dir)
            .cloned()
            .collect();
        let mut imported = |specifier: &str| -> Vec<Arc<GoFile>> {
            let Some(package_dir) = specifier
                .strip_prefix(GO_MODULE)
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                return Vec::new();
            };
            files
                .iter()
                .filter(|file| directory_of(&file.declaring.path) == package_dir)
                .filter(|file| is_package_file(file.declaring.path.rsplit('/').next().unwrap_or_default()))
                .cloned()
                .collect()
        };
        for reference in &section.refs.unbound {
            let edges = package_join::bind(
                &section.path,
                &section.refs.package,
                std::slice::from_ref(reference),
                &section.refs.imports,
                &siblings,
                &mut imported,
            );
            joined.extend(
                edges
                    .iter()
                    .map(|edge| joined_edge(resolved, index, (reference.start, reference.end), edge)),
            );
        }
    }
    joined
}

/// Bind the unbound references of every section through the module-directory join.
fn join_module_sections(lang: LangId, resolved: &[Resolved]) -> Vec<Joined> {
    let files: Vec<DeclaringFile> = resolved
        .iter()
        .filter(|section| is_module_file(&section.path))
        .map(|section| DeclaringFile {
            path: section.path.clone(),
            exports: section.refs.exports.clone(),
        })
        .collect();
    let in_directory = |dir: &str| -> Vec<DeclaringFile> {
        files
            .iter()
            .filter(|file| directory_of(&file.path) == dir)
            .cloned()
            .collect()
    };
    let sources: Vec<(String, ModuleSource)> = resolved
        .iter()
        .filter_map(|section| {
            let l1 = crate::extract::l1::extract_l1(lang, section.masked.as_bytes()).ok()?;
            Some(
                module_blocks(&l1)
                    .into_iter()
                    .filter_map(|(name, source)| {
                        Some((
                            directory_of(&section.path).to_string(),
                            ModuleSource {
                                name: name.to_string(),
                                dir: source_dir(&section.path, source)?,
                            },
                        ))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .flatten()
        .collect();
    let mut joined = Vec::new();
    for (index, section) in resolved.iter().enumerate() {
        if !is_module_file(&section.path) {
            continue;
        }
        let dir = directory_of(&section.path);
        let siblings = in_directory(dir);
        let own_sources: Vec<ModuleSource> = sources
            .iter()
            .filter(|(source_dir, _)| source_dir == dir)
            .map(|(_, source)| source.clone())
            .collect();
        for reference in &section.refs.unbound {
            let edges = bind(
                &section.path,
                std::slice::from_ref(reference),
                &siblings,
                &own_sources,
                &mut |listed: &str| Arc::new(in_directory(listed)),
            );
            joined.extend(
                edges
                    .iter()
                    .map(|edge| joined_edge(resolved, index, (reference.start, reference.end), edge)),
            );
        }
    }
    joined
}

/// Check one stack-graph fixture; see [`check_fixture_with`].
fn check_fixture(lang: LangId, name: &str, src: &str) -> Vec<String> {
    check_fixture_with(Engine::Stackgraph, lang, name, src)
}

/// Check one fixture and return its failures, one message per broken assertion. A fixture with no
/// assertions only has to resolve.
fn check_fixture_with(engine: Engine, lang: LangId, name: &str, src: &str) -> Vec<String> {
    let assertions = parse_assertions(src);
    let ranges = sections(src);
    let multi_file = ranges.len() > 1;
    let mut failures = Vec::new();
    let mut resolved = Vec::new();
    for range in ranges {
        let masked = mask_outside(src, range);
        match resolve_with(engine, lang, masked.as_bytes()) {
            Some(refs) => resolved.push(Resolved {
                range,
                path: section_path(src, range.0),
                masked,
                refs,
            }),
            None => failures.push(format!(
                "{name}: the engine returned no resolution for lines {}-{}",
                range.0, range.1
            )),
        }
    }
    let joins = multi_file && joins_across_files(lang);
    let joined = if joins {
        join_sections(lang, &resolved)
    } else {
        Vec::new()
    };
    for (index, section) in resolved.iter().enumerate() {
        let range = section.range;
        for assertion in assertions
            .iter()
            .filter(|a| (range.0..=range.1).contains(&a.target_line))
        {
            let at = byte_at(&section.masked, assertion.target_line, assertion.column);
            let mut actual: BTreeSet<usize> = section
                .refs
                .intra
                .iter()
                .filter(|edge| edge.use_start <= at && at < edge.use_end)
                .map(|edge| line_of(&section.masked, edge.def_start))
                .collect();
            actual.extend(
                joined
                    .iter()
                    .filter(|edge| edge.section == index && edge.start <= at && at < edge.end)
                    .map(|edge| edge.def_line),
            );
            let holds = if multi_file && !joins {
                // A single-file stitch cannot reach another section's definitions, so they are
                // optional; every definition the assertion lists inside this section is required.
                let reachable: BTreeSet<usize> = assertion
                    .expected
                    .iter()
                    .copied()
                    .filter(|line| (range.0..=range.1).contains(line))
                    .collect();
                actual.is_subset(&assertion.expected) && reachable.is_subset(&actual)
            } else {
                actual == assertion.expected
            };
            if !holds {
                failures.push(format!(
                    "{name}:{}: expected definitions on lines {:?}, found {actual:?}",
                    assertion.at_line, assertion.expected
                ));
            }
        }
    }
    failures
}

/// Every fixture file under `dir`, recursively, sorted by path.
fn fixture_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap_or_else(|e| panic!("read {}: {e}", next.display())) {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Run every fixture of `lang`; the failures of all of them are reported at once.
fn run_language(lang: LangId, min_fixtures: usize) {
    run_fixtures(lang, lang, min_fixtures);
}

/// Run the fixtures under `dir` with the grammar of `lang`, for languages that share one fixture set.
fn run_fixtures(lang: LangId, dir: &str, min_fixtures: usize) {
    run_fixtures_with(Engine::Stackgraph, lang, dir, min_fixtures);
}

/// Run the fixtures of `lang` through the `locals` engine, which must resolve it from its own query.
fn run_locals_fixtures(lang: LangId, min_fixtures: usize) {
    if grammar_unavailable(lang) {
        return;
    }
    assert!(
        matches!(crate::extract::locals::locals_query(lang), Ok(Some(_))),
        "the {lang} locals query is missing or does not compile against the pinned grammar"
    );
    run_fixtures_with(Engine::Locals, lang, lang, min_fixtures);
}

/// Run the fixtures under `dir` of `engine` with the grammar of `lang`.
fn run_fixtures_with(engine: Engine, lang: LangId, dir: &str, min_fixtures: usize) {
    if grammar_unavailable(lang) {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(engine.fixtures());
    let mut failures = Vec::new();
    let mut ran = 0;
    for path in fixture_files(&root.join(dir)) {
        let relative = path
            .strip_prefix(&root)
            .expect("under the fixtures root")
            .to_string_lossy()
            .replace('\\', "/");
        let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {relative}: {e}"));
        failures.extend(check_fixture_with(engine, lang, &relative, &src));
        ran += 1;
    }
    assert!(
        ran >= min_fixtures,
        "{dir}: ran {ran} fixtures with {lang}, expected at least {min_fixtures}"
    );
    assert!(
        failures.is_empty(),
        "{dir} fixtures failed with {lang} through {engine:?}:\n{}",
        failures.join("\n")
    );
}

#[test]
fn assertion_comments_parse() {
    let (column, expected) = parse_assertion("    //   ^ defined: 3, 7").expect("a // assertion");
    assert_eq!(column, 9);
    assert_eq!(expected, BTreeSet::from([3, 7]));
    let (column, expected) = parse_assertion("# ^ defined:").expect("a # assertion");
    assert_eq!(column, 2);
    assert!(expected.is_empty());
    assert!(parse_assertion("// ordinary ^ comment").is_none());
    assert!(parse_assertion("let caret = 1; // ^ defined: 1").is_none());
    assert!(parse_assertion("#------").is_none());
}

#[test]
fn sections_split_on_path_headers_and_keep_line_numbers() {
    let src = "# --- path: a.py ---\nx = 1\n# --- path: b.py ---\ny = 2\n";
    assert_eq!(sections(src), vec![(1, 2), (3, 4)]);
    assert_eq!(sections("x = 1\n"), vec![(1, 1)]);
    assert_eq!(mask_outside(src, (3, 4)), "\n\n# --- path: b.py ---\ny = 2\n");
}

#[test]
fn a_wrong_assertion_is_reported() {
    if grammar_unavailable("bash") {
        return;
    }
    let src = "foo() { :; }\nfoo\n# ^ defined: 2\n";
    let failures = check_fixture("bash", "inline.sh", src);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(
        failures[0].contains("expected definitions on lines {2}"),
        "{failures:?}"
    );
    assert!(check_fixture("bash", "inline.sh", "foo() { :; }\nfoo\n# ^ defined: 1\n").is_empty());
}

#[test]
fn java_fixtures_resolve_as_asserted() {
    run_language("java", 50);
}

#[test]
fn python_fixtures_resolve_as_asserted() {
    run_language("python", 35);
}

#[test]
fn bash_fixtures_resolve_as_asserted() {
    run_language("bash", 4);
}

#[test]
fn csharp_fixtures_resolve_as_asserted() {
    run_language("csharp", 22);
}

#[test]
fn hcl_fixtures_resolve_as_asserted() {
    run_language("hcl", 10);
}

#[test]
fn hcl_fixtures_resolve_as_asserted_with_the_terraform_dialect() {
    run_fixtures("terraform", "hcl", 10);
}

#[test]
fn go_fixtures_resolve_as_asserted() {
    run_language("go", 10);
}

#[test]
fn rust_fixtures_resolve_as_asserted() {
    run_language("rust", 10);
}

#[test]
fn c_fixtures_resolve_as_asserted() {
    run_language("c", 7);
}

#[test]
fn cpp_fixtures_resolve_as_asserted() {
    run_language("cpp", 7);
}

#[test]
fn kotlin_fixtures_resolve_as_asserted() {
    run_language("kotlin", 5);
}

#[test]
fn starlark_fixtures_resolve_as_asserted() {
    run_language("starlark", 12);
}

#[test]
fn proto_fixtures_resolve_as_asserted() {
    run_language("proto", 9);
}

#[test]
fn rust_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("rust", 3);
}

#[test]
fn c_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("c", 4);
}

#[test]
fn cpp_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("cpp", 2);
}

#[test]
fn kotlin_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("kotlin", 2);
}

#[test]
fn dart_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("dart", 2);
}

#[test]
fn elixir_locals_fixtures_resolve_as_asserted() {
    run_locals_fixtures("elixir", 1);
}

#[test]
fn a_use_before_a_later_declaration_binds_to_it_under_locals() {
    if grammar_unavailable("rust") {
        return;
    }
    let src = "fn f() {\n    let first = second;\n    let second = 2;\n}\n";
    let refs = resolve_with(Engine::Locals, "rust", src.as_bytes()).expect("rust resolves through locals");
    let use_at = src.find("second;").expect("use") as u32;
    let def_at = src.rfind("second").expect("def") as u32;
    assert!(
        refs.intra
            .iter()
            .any(|e| e.use_start == use_at && e.def_start == def_at),
        "{:?}",
        refs.intra
    );
}
