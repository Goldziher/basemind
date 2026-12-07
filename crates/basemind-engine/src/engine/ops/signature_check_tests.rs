//! `code signature-check`: signature normalization, the verdict over synthetic inputs and the
//! command through a scanned Rust crate.

use super::*;
use crate::engine::types::change::ChangeSite;
use crate::path::RelPath;

fn definition(signature: Option<&str>, changed: bool) -> SignatureDefinition {
    SignatureDefinition {
        path: RelPath::from("src/f.rs"),
        line: 4,
        kind: ("function").to_string(),
        signature: signature.map(str::to_string),
        changed,
    }
}

fn site(resolution: &'static str) -> ChangeSite {
    ChangeSite {
        path: RelPath::from("src/a.rs"),
        line: 3,
        symbol: None,
        resolution: (resolution).to_string(),
    }
}

fn sites(production: Vec<ChangeSite>, unverified: Vec<ChangeSite>) -> Sites {
    Sites {
        production,
        tests: Vec::new(),
        other_roots: Vec::new(),
        unverified,
    }
}

#[test]
fn whitespace_does_not_make_a_signature_different() {
    for (a, b) in [
        ("fn f(a: u32) -> bool", "fn  f( a : u32 )  ->  bool"),
        ("def f(a, b)", "def f(a,b)"),
        ("fn f<T>(x: &T)", "fn f< T >( x: & T )"),
    ] {
        assert!(same_signature(a, b), "{a} vs {b}");
    }
    for (a, b) in [
        ("fn f(a: u32)", "fn f(a: u64)"),
        ("fn f(a: u32)", "fn f(a: u32, b: u32)"),
        ("fn f(a: u32)", "fn g(a: u32)"),
    ] {
        assert!(!same_signature(a, b), "{a} vs {b}");
    }
}

#[test]
fn a_changed_signature_with_a_proven_caller_is_breaking() {
    let defs = [definition(Some("fn f()"), true)];
    let found = verdict(&defs, &sites(vec![site("imported")], Vec::new()), true);
    assert_eq!(found, SignatureVerdict::Breaking);
}

#[test]
fn a_name_only_site_is_unverified_and_never_breakage() {
    let defs = [definition(Some("fn f()"), true)];
    let found = verdict(&defs, &sites(Vec::new(), vec![site("name_only")]), true);
    assert_eq!(found, SignatureVerdict::Unverified);
}

#[test]
fn a_clean_answer_needs_a_trusted_index_and_a_known_signature() {
    let known = [definition(Some("fn f()"), false)];
    assert_eq!(
        verdict(&known, &sites(Vec::new(), Vec::new()), true),
        SignatureVerdict::Unchanged
    );
    assert_eq!(
        verdict(&known, &sites(Vec::new(), Vec::new()), false),
        SignatureVerdict::Unverified
    );
    let unknown = [definition(None, true)];
    assert_eq!(
        verdict(&unknown, &sites(Vec::new(), Vec::new()), true),
        SignatureVerdict::Unverified
    );
    assert_eq!(
        verdict(&[], &sites(Vec::new(), Vec::new()), true),
        SignatureVerdict::Unverified
    );
}

#[test]
fn a_changed_signature_nothing_calls_is_no_callers() {
    let defs = [definition(Some("fn f()"), true)];
    assert_eq!(
        verdict(&defs, &sites(Vec::new(), Vec::new()), true),
        SignatureVerdict::NoCallers
    );
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;

    fn workspace() -> (tempfile::TempDir, Workspace) {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        crate::engine::ops::graph_report::tests::rust_crate(dir.path());
        let ws = crate::engine::ops::graph_report::tests::scanned_workspace(dir.path(), false);
        (dir, ws)
    }

    #[test]
    fn a_new_parameter_is_a_change_and_the_callers_are_listed_never_a_clean_answer() {
        let (dir, ws) = workspace();
        let before = std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap();
        let answer = ws
            .code_signature_check(SignatureCheckParams {
                symbol: "ay".to_string(),
                new_signature: "pub fn ay(extra: u32)".to_string(),
            })
            .expect("signature check");
        assert_eq!(answer.definitions.len(), 1);
        assert!(answer.definitions[0].changed);
        assert!(matches!(
            answer.verdict,
            SignatureVerdict::Breaking | SignatureVerdict::Unverified
        ));
        let listed = answer.callers.len() + answer.unverified.len();
        assert_eq!(listed, 2);
        assert_eq!(std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap(), before);
    }

    #[test]
    fn an_empty_signature_or_unknown_symbol_is_refused() {
        let (_dir, ws) = workspace();
        let empty = ws.code_signature_check(SignatureCheckParams {
            symbol: "ay".to_string(),
            new_signature: "  ".to_string(),
        });
        assert!(empty.is_err());
        let unknown = ws.code_signature_check(SignatureCheckParams {
            symbol: "no_such_thing".to_string(),
            new_signature: "fn x()".to_string(),
        });
        assert!(unknown.is_err());
    }
}
