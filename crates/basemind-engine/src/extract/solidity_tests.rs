//! The Solidity override (`src/queries/solidity.scm`): it keeps every declaration and call the TSLP
//! `tags.scm` fallback extracted and adds the file's `import` directives, each with the quoted path
//! as written. The fixture is `tests/fixtures/solidity/Token.sol`.

use super::l1::extract_l1;
use super::{FileMapL1, SymbolKind};
use crate::lang::{QueryKind, extract_section, language, try_get_query, tslp_tags_adapted, with_parser};
use tree_sitter::{Query, Tree};

const TOKEN: &str = include_str!("../../../../tests/fixtures/solidity/Token.sol");

fn outline() -> FileMapL1 {
    extract_l1("solidity", TOKEN.as_bytes()).expect("the fixture outlines")
}

fn parse() -> Tree {
    with_parser("solidity", |p| p.parse(TOKEN, None))
        .expect("the parser loads")
        .expect("the fixture parses")
}

fn name_spans(query: &Query, tree: &Tree) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    super::query_walk::for_each_match(query, tree.root_node(), TOKEN.as_bytes(), |m| {
        for cap in m.captures() {
            if super::capture_name(query, cap.index) == "symbol.name" {
                spans.push((cap.node.start_byte(), cap.node.end_byte()));
            }
        }
    })
    .expect("query walk");
    spans.sort_unstable();
    spans
}

#[test]
fn solidity_symbols_keep_what_the_tslp_fallback_extracted() {
    let adapted = tslp_tags_adapted("solidity").expect("TSLP ships a solidity tags.scm");
    let grammar = language("solidity").expect("the grammar loads");
    let tree = parse();
    let fallback_src = extract_section(&adapted, QueryKind::Symbols.name()).expect("fallback section");
    let fallback = Query::new(&grammar, &fallback_src).expect("the fallback compiles");
    let ours = try_get_query("solidity", QueryKind::Symbols)
        .expect("the override compiles")
        .expect("the override has a symbols section");
    let (want, got) = (name_spans(&fallback, &tree), name_spans(&ours, &tree));
    assert!(!want.is_empty(), "the fixture exercises the fallback");
    let missing: Vec<_> = want.iter().filter(|span| !got.contains(span)).collect();
    assert!(
        missing.is_empty(),
        "solidity symbols lost fallback declarations: {missing:?}"
    );
}

#[test]
fn solidity_outline_lists_its_declarations() {
    let l1 = outline();
    for (name, kind) in [
        ("Safe", SymbolKind::Interface),
        ("Token", SymbolKind::Class),
        ("Moved", SymbolKind::Class),
        ("move", SymbolKind::Method),
        ("helper", SymbolKind::Function),
    ] {
        assert!(
            l1.symbols.iter().any(|s| s.name == name && s.kind == kind),
            "missing {name} as {kind:?}: {:?}",
            l1.symbols
        );
    }
}

#[test]
fn solidity_import_directives_carry_the_quoted_path() {
    let modules: Vec<_> = outline().imports.iter().map(|i| i.module.clone()).collect();
    assert_eq!(
        modules,
        [
            Some("\"./IToken.sol\"".to_string()),
            Some("'../lib/Math.sol'".to_string()),
            Some("\"@oz/access/Ownable.sol\"".to_string()),
        ]
    );
}
