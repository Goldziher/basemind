use std::path::Path;
use std::sync::Mutex;

use super::*;
use crate::intel::resolve::resolve_file;

const VAULT: &str = include_str!("../../../../tests/fixtures/solidity/Vault.sol");

/// Serializes the tests that change the process-wide Solidity engine choice.
static ENGINE_CHOICE: Mutex<()> = Mutex::new(());

/// The byte offset of `name` within the first occurrence of `context` in `src`.
fn at(src: &str, context: &str, name: &str) -> u32 {
    let start = src
        .find(context)
        .unwrap_or_else(|| panic!("{context:?} is not in the source"));
    let inner = context
        .find(name)
        .unwrap_or_else(|| panic!("{name:?} is not in {context:?}"));
    u32::try_from(start + inner).expect("offset fits")
}

fn vault() -> FileResolvedRefs {
    resolve_solidity("solidity", VAULT.as_bytes()).expect("the fixture resolves with Slang")
}

/// The definition offsets the identifier of `name` inside `use_context` binds to.
fn bound(refs: &FileResolvedRefs, use_context: &str, name: &str) -> Vec<u32> {
    let use_start = at(VAULT, use_context, name);
    refs.intra
        .iter()
        .filter(|edge| edge.use_start == use_start)
        .map(|edge| {
            assert_eq!(edge.use_end - edge.use_start, u32::try_from(name.len()).expect("small"));
            assert_eq!(edge.def_end - edge.def_start, u32::try_from(name.len()).expect("small"));
            edge.def_start
        })
        .collect()
}

#[test]
fn the_engine_and_every_edge_are_slangs() {
    let refs = vault();
    assert_eq!(refs.engine, Some(ResolveEngine::Slang));
    assert_eq!(refs.degraded_reason, None);
    assert!(refs.intra.windows(2).all(|pair| pair[0].use_start <= pair[1].use_start));
}

#[test]
fn a_parameter_use_binds_to_its_parameter() {
    let refs = vault();
    assert_eq!(
        bound(&refs, "return a + b", "a"),
        [at(VAULT, "uint256 a, uint256 b", "a")]
    );
    assert_eq!(
        bound(&refs, "return a + b", "b"),
        [at(VAULT, "uint256 a, uint256 b", "b")]
    );
}

#[test]
fn a_modifier_use_binds_to_the_modifier() {
    assert_eq!(
        bound(&vault(), "public virtual onlyOwner", "onlyOwner"),
        [at(VAULT, "modifier onlyOwner", "onlyOwner")]
    );
}

#[test]
fn an_event_and_the_state_variable_it_reads_bind_to_their_declarations() {
    let refs = vault();
    assert_eq!(
        bound(&refs, "emit OwnerChanged(owner)", "OwnerChanged"),
        [at(VAULT, "event OwnerChanged", "OwnerChanged")]
    );
    assert_eq!(
        bound(&refs, "emit OwnerChanged(owner)", "owner"),
        [at(VAULT, "address internal owner", "owner")]
    );
}

#[test]
fn a_base_contract_in_the_inheritance_list_binds_to_the_contract() {
    assert_eq!(
        bound(&vault(), "contract Vault is Owned", "Owned"),
        [at(VAULT, "abstract contract Owned", "Owned")]
    );
}

#[test]
fn a_library_call_binds_the_library_and_its_function() {
    let refs = vault();
    let add = at(VAULT, "function add(uint256 a", "add");
    assert_eq!(
        bound(&refs, "Safe.add(total, amount)", "Safe"),
        [at(VAULT, "library Safe", "Safe")]
    );
    assert_eq!(bound(&refs, "Safe.add(total, amount)", "add"), [add]);
}

#[test]
fn a_using_for_call_binds_to_the_library_function() {
    assert_eq!(
        bound(&vault(), "total.add(amount)", "add"),
        [at(VAULT, "function add(uint256 a", "add")]
    );
}

#[test]
fn super_binds_to_the_base_contracts_function_not_the_override() {
    assert_eq!(
        bound(&vault(), "super.setOwner(next)", "setOwner"),
        [at(VAULT, "function setOwner(address next) public virtual", "setOwner")]
    );
}

#[test]
fn an_overloaded_call_binds_only_to_overloads_of_that_name() {
    let refs = vault();
    let first = at(VAULT, "function deposit(uint256 amount) public", "deposit");
    let second = at(VAULT, "function deposit(uint256 amount, address who)", "deposit");
    let targets = bound(&refs, "deposit(amount);", "deposit");
    assert!(!targets.is_empty(), "the call binds to a declaration");
    assert!(
        targets.iter().all(|target| *target == first || *target == second),
        "{targets:?} must be among the overloads {first} and {second}"
    );
}

#[test]
fn a_file_level_constant_use_binds_to_its_declaration() {
    assert_eq!(
        bound(&vault(), "return LIMIT", "LIMIT"),
        [at(VAULT, "constant LIMIT", "LIMIT")]
    );
}

#[test]
fn the_top_level_declarations_are_the_exports() {
    let exports: Vec<_> = vault().exports.into_iter().map(|e| (e.name, e.name_start)).collect();
    assert_eq!(
        exports,
        [
            ("Safe".to_string(), at(VAULT, "library Safe", "Safe")),
            ("Owned".to_string(), at(VAULT, "abstract contract Owned", "Owned")),
            ("Vault".to_string(), at(VAULT, "contract Vault is", "Vault")),
            ("LIMIT".to_string(), at(VAULT, "constant LIMIT", "LIMIT")),
            ("Denied".to_string(), at(VAULT, "error Denied", "Denied")),
            ("helper".to_string(), at(VAULT, "function helper()", "helper")),
        ]
    );
}

#[test]
fn import_directives_are_named_symbols_and_module_only_files() {
    let named = |local: &str, imported: &str, context: &str| ImportEdge {
        local: local.to_string(),
        specifier: "./IToken.sol".to_string(),
        imported: Some(imported.to_string()),
        is_type: false,
        local_start: at(VAULT, context, local),
        module_only: false,
    };
    let module_only = |specifier: &str, context: &str, path: &str| ImportEdge {
        local: String::new(),
        specifier: specifier.to_string(),
        imported: None,
        is_type: false,
        local_start: at(VAULT, context, path),
        module_only: true,
    };
    assert_eq!(
        vault().imports,
        [
            named("Token", "IToken", "as Token"),
            named("Ownable", "Ownable", ", Ownable}"),
            module_only("./Math.sol", "import \"./Math.sol\"", "\"./Math.sol\""),
            module_only("../lib/Util.sol", "from \"../lib/Util.sol\"", "\"../lib/Util.sol\""),
        ]
    );
}

#[test]
fn the_pragma_selects_the_grammar_version() {
    let legacy = "pragma solidity ^0.4.24;\ncontract A {\n    uint x;\n    function() public payable { x = 1; }\n}\n";
    let refs = resolve_solidity("solidity", legacy.as_bytes()).expect("0.4 grammar accepts an unnamed fallback");
    assert_eq!(
        refs.intra
            .iter()
            .map(|edge| (edge.use_start, edge.def_start))
            .collect::<Vec<_>>(),
        [(at(legacy, "x = 1", "x"), at(legacy, "uint x", "x"))]
    );
    let modern = legacy.replace("^0.4.24", "^0.8.0");
    assert_eq!(
        resolve_solidity("solidity", modern.as_bytes()).err(),
        Some(DegradedReason::Error),
        "the same body is a parse error under 0.8"
    );
}

#[test]
fn a_file_without_a_pragma_parses_under_the_latest_version() {
    let refs = resolve_solidity("solidity", b"contract A { uint x; function f() public { x = 1; } }")
        .expect("no pragma means the latest version");
    assert_eq!(refs.intra.len(), 1);
}

#[test]
fn a_pragma_no_supported_version_satisfies_is_unsupported() {
    assert_eq!(
        resolve_solidity("solidity", b"pragma solidity <0.4.0;\ncontract A {}\n").err(),
        Some(DegradedReason::Unsupported)
    );
}

#[test]
fn a_parse_error_is_an_error() {
    assert_eq!(
        resolve_solidity("solidity", b"contract A {").err(),
        Some(DegradedReason::Error)
    );
}

#[test]
fn a_source_that_is_not_utf8_is_left_to_tree_sitter() {
    assert_eq!(
        resolve_solidity("solidity", &[0xff, 0xfe, 0x00]).err(),
        Some(DegradedReason::NonUtf8)
    );
}

#[test]
fn a_source_over_the_size_cap_is_left_to_tree_sitter() {
    let big = " ".repeat(MAX_SOURCE_BYTES + 1);
    assert_eq!(
        resolve_solidity("solidity", big.as_bytes()).err(),
        Some(DegradedReason::NodeCap)
    );
}

#[test]
fn a_file_that_overruns_the_wall_clock_budget_degrades_with_a_timeout() {
    assert_eq!(
        resolve_within("solidity", VAULT.as_bytes(), Duration::ZERO).err(),
        Some(DegradedReason::Timeout)
    );
}

#[test]
fn a_file_within_the_wall_clock_budget_resolves() {
    let refs = resolve_within("solidity", VAULT.as_bytes(), Duration::from_secs(60)).expect("resolves in budget");
    assert_eq!(refs.engine, Some(ResolveEngine::Slang));
}

#[test]
fn the_dispatcher_resolves_solidity_with_slang_and_degrades_a_broken_file() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let healthy = resolve_file("solidity", Path::new("Vault.sol"), VAULT.as_bytes(), true);
    assert_eq!(
        (healthy.engine, healthy.degraded_reason),
        (Some(ResolveEngine::Slang), None)
    );
    let broken = resolve_file("solidity", Path::new("Broken.sol"), b"contract A {", true);
    assert_eq!(broken.degraded_reason, Some(DegradedReason::Error));
    assert_ne!(broken.engine, Some(ResolveEngine::Slang));
}

#[test]
fn precise_resolution_off_skips_slang() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let refs = resolve_file("solidity", Path::new("Vault.sol"), VAULT.as_bytes(), false);
    assert_ne!(refs.engine, Some(ResolveEngine::Slang));
    assert_eq!(refs.degraded_reason, None);
}

#[test]
fn tree_sitter_selected_skips_slang_at_the_dispatcher_and_stamps_zero() {
    let _choice = ENGINE_CHOICE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    configure(SolidityResolver::TreeSitter);
    let refs = resolve_file("solidity", Path::new("Vault.sol"), VAULT.as_bytes(), true);
    let (selected_under_tree_sitter, stamp_under_tree_sitter) = (selected(), stamp());
    let ruleset = crate::intel::resolve_cache::ruleset_stamp("solidity");
    configure(SolidityResolver::Slang);
    assert_ne!(refs.engine, Some(ResolveEngine::Slang));
    assert!(!selected_under_tree_sitter);
    assert_eq!((stamp_under_tree_sitter, ruleset), (0, 0));
    assert_eq!(stamp(), ENGINE_STAMP);
    assert_eq!(crate::intel::resolve_cache::ruleset_stamp("solidity"), ENGINE_STAMP);
}

#[test]
fn the_stamp_differs_per_engine() {
    assert_ne!(
        engine_stamp(SolidityResolver::Slang),
        engine_stamp(SolidityResolver::TreeSitter)
    );
}
