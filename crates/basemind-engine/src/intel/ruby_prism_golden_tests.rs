//! Golden-edge suite for the prism Ruby engine.
//!
//! A fixture is a Ruby file under `tests/fixtures/intel/ruby/` whose comments assert what a name
//! binds to, in the format of the JS and stack-graph suites: the comment `# ^ defined: 2, 9` sits on
//! the line after the source line it speaks about, with the caret under a character of the
//! reference, and the numbers are the 1-based lines of the definitions it resolves to. An empty list
//! asserts that the position has no intra-file edge, which pins what Ruby does not bind in the file:
//! a constant looked up from a class opened as `class A::B`, a call to `new`, a local that only
//! lives in a block.
//!
//! The suite is the gate for a `ruby-prism` bump: every assertion must hold, with no tolerance.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

/// Fixtures root, relative to this crate.
const FIXTURES: &str = "../../tests/fixtures/intel/ruby";

/// The fixture files; one added without an entry here, or one dropped, fails
/// [`every_fixture_file_is_listed`].
const RUBY_FIXTURES: [&str; 4] = ["constants.rb", "locals.rb", "methods.rb", "reopened.rb"];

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

fn fixture(name: &str) -> String {
    let path = fixtures_root().join(name);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

/// The caret column and expected definition lines of the `defined:` assertion on `line`, if it is one.
fn parse_assertion(line: &str) -> Option<(usize, BTreeSet<usize>)> {
    let body = line.trim_start().strip_prefix('#')?;
    let caret_in_body = body.find('^')?;
    if !body[..caret_in_body].trim().is_empty() {
        return None;
    }
    let list = body[caret_in_body..]
        .trim_start_matches('^')
        .trim()
        .strip_prefix("defined:")?;
    let expected = list
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| {
            item.parse::<usize>()
                .unwrap_or_else(|_| panic!("bad line number {item:?} in {line:?}"))
        })
        .collect();
    let indent = line.len() - line.trim_start().len();
    Some((indent + 1 + caret_in_body, expected))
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
fn definitions_at(refs: &FileResolvedRefs, source: &str, byte: u32) -> BTreeSet<usize> {
    refs.intra
        .iter()
        .filter(|edge| (edge.use_start..edge.use_end).contains(&byte))
        .map(|edge| line_of(source, edge.def_start))
        .collect()
}

/// Resolve `source` and return every assertion that does not hold, as a message each.
fn violations(name: &str, source: &str) -> Vec<String> {
    let refs = match resolve(source.as_bytes()) {
        Ok(refs) => refs,
        Err(reason) => return vec![format!("{name}: prism gave up on the file ({})", reason.as_str())],
    };
    let mut failures = Vec::new();
    for assertion in parse_assertions(source) {
        let byte = byte_at(source, assertion.target_line, assertion.column);
        let found = definitions_at(&refs, source, byte);
        if found != assertion.expected {
            failures.push(format!(
                "{name}:{} (line {}, column {}): expected definitions {:?}, found {:?}",
                assertion.at_line, assertion.target_line, assertion.column, assertion.expected, found
            ));
        }
    }
    failures
}

#[test]
fn every_golden_edge_in_the_ruby_fixtures_holds() {
    let mut asserted = Vec::new();
    for name in RUBY_FIXTURES {
        let source = fixture(name);
        let failures = violations(name, &source);
        assert!(failures.is_empty(), "golden edges broke:\n{}", failures.join("\n"));
        asserted.push(parse_assertions(&source).len());
    }
    assert_eq!(asserted, [10, 10, 7, 2], "assertions per Ruby fixture");
}

#[test]
fn every_fixture_file_is_listed() {
    let mut on_disk: Vec<String> = fs::read_dir(fixtures_root())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    on_disk.sort_unstable();
    assert_eq!(on_disk, RUBY_FIXTURES, "fixture files under ruby/");
}

#[test]
fn a_wrong_assertion_is_reported() {
    let source = "a = 1\nb = a\n#   ^ defined: 2\n";
    assert_eq!(
        violations("inline.rb", source),
        ["inline.rb:3 (line 2, column 4): expected definitions {2}, found {1}"]
    );
}

#[test]
fn a_missing_edge_is_reported() {
    let source = "a = 1\nb = a\n#   ^ defined:\n";
    assert_eq!(
        violations("inline.rb", source),
        ["inline.rb:3 (line 2, column 4): expected definitions {}, found {1}"]
    );
}
