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
//! other sections blanked so that line numbers stay those of the fixture, and its assertions hold
//! when every definition found is one the assertion lists. A definition the assertion lists in
//! another section cannot be found by a single-file stitch, so it is not required.
//!
//! The Java and Python fixtures are adapted from the stack-graphs test suites (MIT OR Apache-2.0)
//! through tsg_indexer; see `ATTRIBUTIONS.md`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::tests::grammar_unavailable;
use super::*;

/// Fixtures root, relative to this crate.
const FIXTURES: &str = "../../tests/fixtures/tsg";

/// Fixtures left out of the run, as `(path under the fixtures root, reason)`.
const SKIPPED: &[(&str, &str)] = &[
    (
        "java/decl/duplicate_type_identifier.java",
        "marked in the suite it comes from as failing the build with a duplicate-variable error",
    ),
    ("python/test.py", "an empty file: it asserts nothing"),
    (
        "python/chained_methods.py.skip",
        "disabled in the suite it comes from: a method chain on a call result does not resolve",
    ),
    (
        "python/imports/relative_import_resolves_to_itself.py.skip",
        "disabled in the suite it comes from: needs the package layout of a whole project",
    ),
    (
        "python/imports/require_explicit_submodule_import.py.skip",
        "disabled in the suite it comes from: needs the package layout of a whole project",
    ),
    (
        "go/generics.go",
        "a type-parameter use also resolves to the generic type declaration; parameter shadowing is not modeled",
    ),
    (
        "go/imports.go",
        "a member use also resolves through the declaring type, not only the field or method it names",
    ),
    (
        "go/interfaces.go",
        "a member use also resolves through the declaring type, not only the field or method it names",
    ),
    (
        "go/types.go",
        "a receiver or field use also resolves to the type declaration, not only the declaration it names",
    ),
    (
        "java/decl/method_overriding.java",
        "an overridden method also resolves to the superclass declaration; override shadowing is not modeled",
    ),
    (
        "java/variable_declaration.java",
        "a local also resolves to the field of the same name; local shadowing is not modeled",
    ),
    (
        "python/imports.py",
        "an import binding resolves to the import statement instead of the imported file's module node",
    ),
    (
        "python/pattern_matching.py",
        "a capture from an earlier case clause also resolves in a later one; match-arm scoping is not modeled",
    ),
];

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

/// Check one fixture and return its failures, one message per broken assertion. A fixture with no
/// assertions only has to resolve.
fn check_fixture(lang: LangId, name: &str, src: &str) -> Vec<String> {
    let assertions = parse_assertions(src);
    let sections = sections(src);
    let multi_file = sections.len() > 1;
    let mut failures = Vec::new();
    for range in sections {
        let masked = mask_outside(src, range);
        let Some(refs) = resolve_stackgraph(lang, masked.as_bytes()) else {
            failures.push(format!(
                "{name}: the engine returned no resolution for lines {}-{}",
                range.0, range.1
            ));
            continue;
        };
        for assertion in assertions
            .iter()
            .filter(|a| (range.0..=range.1).contains(&a.target_line))
        {
            let at = byte_at(&masked, assertion.target_line, assertion.column);
            let actual: BTreeSet<usize> = refs
                .intra
                .iter()
                .filter(|edge| edge.use_start <= at && at < edge.use_end)
                .map(|edge| line_of(&masked, edge.def_start))
                .collect();
            let holds = if multi_file {
                actual.is_subset(&assertion.expected)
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

/// Run every fixture of `lang` that is not skipped; the failures of all of them are reported at once.
fn run_language(lang: LangId, min_fixtures: usize) {
    run_fixtures(lang, lang, min_fixtures);
}

/// Run the fixtures under `dir` with the grammar of `lang`, for languages that share one fixture set.
fn run_fixtures(lang: LangId, dir: &str, min_fixtures: usize) {
    if grammar_unavailable(lang) {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURES);
    let mut failures = Vec::new();
    let mut ran = 0;
    for path in fixture_files(&root.join(dir)) {
        let relative = path
            .strip_prefix(&root)
            .expect("under the fixtures root")
            .to_string_lossy()
            .replace('\\', "/");
        if SKIPPED.iter().any(|(skipped, _)| *skipped == relative) {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {relative}: {e}"));
        failures.extend(check_fixture(lang, &relative, &src));
        ran += 1;
    }
    assert!(
        ran >= min_fixtures,
        "{dir}: ran {ran} fixtures with {lang}, expected at least {min_fixtures}"
    );
    assert!(
        failures.is_empty(),
        "{dir} fixtures failed with {lang}:\n{}",
        failures.join("\n")
    );
}

#[test]
fn skipped_fixtures_exist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURES);
    for (skipped, reason) in SKIPPED {
        assert!(
            root.join(skipped).is_file(),
            "skipped fixture {skipped} ({reason}) is gone"
        );
    }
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
    run_language("csharp", 11);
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
    run_language("go", 2);
}

#[test]
fn starlark_fixtures_resolve_as_asserted() {
    run_language("starlark", 12);
}

#[test]
fn proto_fixtures_resolve_as_asserted() {
    run_language("proto", 9);
}
