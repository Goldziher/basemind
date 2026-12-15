//! Tests of the Protocol Buffers facts read from a `protox-parse` descriptor.

use super::*;

const EDITION: &str = include_str!("../../../../tests/fixtures/intel/proto/edition.proto");
const INVOICE: &str = include_str!("../../../../tests/fixtures/intel/proto/acme/v1/invoice.proto");

/// The byte of `needle` inside the first `anchor` of `text`.
fn offset(text: &str, anchor: &str, needle: &str) -> u32 {
    let at = text.find(anchor).expect("anchor");
    (at + anchor.find(needle).expect("needle")) as u32
}

fn facts(text: &str) -> FileResolvedRefs {
    resolve(text.as_bytes()).expect("facts")
}

fn export_names(refs: &FileResolvedRefs) -> Vec<&str> {
    refs.exports.iter().map(|export| export.name.as_str()).collect()
}

fn edge(text: &str, use_at: (&str, &str), def_at: (&str, &str)) -> (u32, u32) {
    (offset(text, use_at.0, use_at.1), offset(text, def_at.0, def_at.1))
}

#[test]
fn declarations_are_exported_under_their_qualified_names_without_map_entries() {
    let refs = facts(INVOICE);
    assert_eq!(
        export_names(&refs),
        [
            "acme.v1.Invoice",
            "acme.v1.Invoice.Line",
            "acme.v1.Billing",
            "acme.v1.Billing.Get",
            "acme.v1.Billing.Pay"
        ]
    );
    assert_eq!(
        refs.exports[0].name_start,
        offset(INVOICE, "message Invoice", "Invoice")
    );
    assert_eq!(refs.engine, Some(ResolveEngine::Protox));
}

#[test]
fn a_reference_the_file_declares_binds_in_the_file_by_the_innermost_scope() {
    let refs = facts(INVOICE);
    let line = edge(INVOICE, ("Line first", "Line"), ("message Line", "Line"));
    let rpc = edge(INVOICE, ("Get(Invoice)", "Invoice"), ("message Invoice", "Invoice"));
    let got: Vec<(u32, u32)> = refs.intra.iter().map(|e| (e.use_start, e.def_start)).collect();
    assert!(got.contains(&line), "{got:?}");
    assert!(got.contains(&rpc), "{got:?}");
}

#[test]
fn references_to_other_files_are_unbound_with_their_scope_and_last_segment_span() {
    let refs = facts(INVOICE);
    let unbound: Vec<(&str, &str, u32)> = refs
        .unbound
        .iter()
        .map(|reference| (reference.path[0].as_str(), reference.path[1].as_str(), reference.start))
        .collect();
    let want = [
        (
            "acme.v1.Invoice.Line",
            "common.Money.Unit",
            offset(INVOICE, "common.Money.Unit unit", "Unit"),
        ),
        (
            "acme.v1.Invoice",
            "common.Money",
            offset(INVOICE, "common.Money total", "Money"),
        ),
        (
            "acme.v1.Invoice",
            ".common.Money",
            offset(INVOICE, ".common.Money absolute", "Money"),
        ),
        (
            "acme.v1.Invoice",
            "common.Money",
            offset(INVOICE, "common.Money> by_currency", "Money"),
        ),
        ("acme.v1.Invoice", "Status", offset(INVOICE, "Status status", "Status")),
        (
            "acme.v1.Billing",
            "common.Money",
            offset(INVOICE, "Pay(common.Money)", "Money"),
        ),
        (
            "acme.v1.Billing",
            "Receipt",
            offset(INVOICE, "returns (Receipt)", "Receipt"),
        ),
    ];
    for expected in want {
        assert!(unbound.contains(&expected), "{expected:?} missing from {unbound:?}");
    }
    assert_eq!(unbound.len(), want.len());
}

#[test]
fn an_inner_declaration_shadows_an_outer_one_of_the_same_name() {
    let text = "syntax = \"proto3\";\npackage p;\nmessage Foo {}\nmessage Outer {\n  message Foo {}\n  Foo a = 1;\n}\nmessage Other {\n  Foo b = 1;\n}\n";
    let refs = facts(text);
    let inner = edge(text, ("Foo a", "Foo"), ("message Foo {}\n  Foo a", "Foo"));
    let outer = edge(text, ("Foo b", "Foo"), ("message Foo {}\nmessage Outer", "Foo"));
    let got: Vec<(u32, u32)> = refs.intra.iter().map(|e| (e.use_start, e.def_start)).collect();
    assert_eq!(got, [inner, outer]);
}

#[test]
fn an_extension_name_in_an_option_is_a_reference() {
    let text = "syntax = \"proto3\";\npackage p;\nimport \"google/protobuf/descriptor.proto\";\nextend google.protobuf.MessageOptions {\n  string tag = 50000;\n}\nmessage M {\n  option (p.tag) = \"x\";\n}\n";
    let refs = facts(text);
    let got: Vec<(u32, u32)> = refs.intra.iter().map(|e| (e.use_start, e.def_start)).collect();
    assert_eq!(got, [edge(text, ("(p.tag)", "tag"), ("string tag", "tag"))]);
}

#[test]
fn an_edition_file_parses_through_the_same_length_shim() {
    let refs = facts(EDITION);
    assert_eq!(export_names(&refs), ["ed.Holder", "ed.Item"]);
    let got: Vec<(u32, u32)> = refs.intra.iter().map(|e| (e.use_start, e.def_start)).collect();
    assert_eq!(got, [edge(EDITION, ("Item item", "Item"), ("message Item", "Item"))]);
}

#[test]
fn the_shim_keeps_the_length_and_leaves_other_text_alone() {
    let shimmed = shim_edition(EDITION);
    assert_eq!(shimmed.len(), EDITION.len());
    assert!(shimmed.starts_with("syntax=\"proto3\";"));
    assert_eq!(&shimmed[17..], &EDITION[17..]);
    assert_eq!(shim_edition(INVOICE), INVOICE);
}

#[test]
fn a_syntax_error_or_invalid_utf8_degrades_the_file() {
    assert_eq!(resolve(b"message {").err(), Some(DegradedReason::Error));
    assert_eq!(resolve(&[0xff, 0xfe]).err(), Some(DegradedReason::NonUtf8));
}

#[test]
fn lookup_candidates_run_from_the_innermost_scope_out_to_the_root() {
    assert_eq!(candidates("a.b.M", "x.Y"), ["a.b.M.x.Y", "a.b.x.Y", "a.x.Y", "x.Y"]);
    assert_eq!(candidates("a.b.M", ".c.D"), ["c.D"]);
    assert_eq!(candidates("", "Z"), ["Z"]);
}

mod options {
    use super::*;

    const FILE: &str = include_str!("../../../../tests/fixtures/intel/proto/options/file.proto");
    const MESSAGE: &str = include_str!("../../../../tests/fixtures/intel/proto/options/message.proto");
    const FIELD: &str = include_str!("../../../../tests/fixtures/intel/proto/options/field.proto");
    const ENUM_VALUE: &str = include_str!("../../../../tests/fixtures/intel/proto/options/enum_value.proto");
    const ABSOLUTE: &str = include_str!("../../../../tests/fixtures/intel/proto/options/absolute.proto");
    const SERVICE_RPC: &str = include_str!("../../../../tests/fixtures/intel/proto/options/service_rpc.proto");
    const AGGREGATE: &str = include_str!("../../../../tests/fixtures/intel/proto/options/aggregate.proto");
    const SUBFIELD: &str = include_str!("../../../../tests/fixtures/intel/proto/options/subfield.proto");
    const BUILTIN: &str = include_str!("../../../../tests/fixtures/intel/proto/options/builtin.proto");

    fn edges(text: &str) -> Vec<(u32, u32)> {
        facts(text).intra.iter().map(|e| (e.use_start, e.def_start)).collect()
    }

    /// The edge from `name` inside the option written as `use_anchor` to its extension declaration.
    fn option_edge(text: &str, name: &str, use_anchor: &str, def_anchor: &str) -> (u32, u32) {
        edge(text, (use_anchor, name), (def_anchor, name))
    }

    #[test]
    fn an_extension_name_binds_in_every_option_form_that_names_one_on_its_own() {
        let cases = [
            (FILE, "file_tag", "(file_tag) = \"x\"", "file_tag = 50001"),
            (MESSAGE, "msg_tag", "(msg_tag) = \"x\"", "msg_tag = 50002"),
            (FIELD, "field_tag", "(field_tag) = 1", "field_tag = 50003"),
            (ENUM_VALUE, "value_flag", "(value_flag) = true", "value_flag = 50004"),
            (ABSOLUTE, "abs_tag", "(.opts.abs_tag)", "abs_tag = 50005"),
        ];
        for (text, name, use_anchor, def_anchor) in cases {
            assert_eq!(edges(text), [option_edge(text, name, use_anchor, def_anchor)], "{name}");
        }
    }

    #[test]
    fn a_service_and_an_rpc_option_each_bind_to_their_extension() {
        assert_eq!(
            edges(SERVICE_RPC),
            [
                option_edge(
                    SERVICE_RPC,
                    "service_tag",
                    "(service_tag) = \"s\"",
                    "service_tag = 50006"
                ),
                option_edge(SERVICE_RPC, "rpc_tag", "(rpc_tag) = \"r\"", "rpc_tag = 50007"),
            ]
        );
    }

    #[test]
    fn an_aggregate_valued_option_binds_its_extension_name_and_not_the_message_fields() {
        let meta_type = edge(AGGREGATE, ("Meta meta = 50008", "Meta"), ("message Meta", "Meta"));
        let option = option_edge(AGGREGATE, "meta", "(meta) = {", "meta = 50008");
        assert_eq!(edges(AGGREGATE), [meta_type, option]);
    }

    #[test]
    fn an_option_that_selects_a_sub_field_of_an_extension_binds_the_extension_name() {
        let meta_type = edge(SUBFIELD, ("Meta meta = 50009", "Meta"), ("message Meta", "Meta"));
        let option = option_edge(SUBFIELD, "meta", "(meta).owner", "meta = 50009");
        assert_eq!(edges(SUBFIELD), [meta_type, option]);
    }

    #[test]
    fn built_in_options_name_no_symbol() {
        let refs = facts(BUILTIN);
        assert_eq!(refs.intra, []);
        assert_eq!(refs.unbound, []);
        assert_eq!(export_names(&refs), ["opts.Plain"]);
    }

    #[test]
    fn a_file_over_its_time_budget_degrades_with_a_timeout() {
        assert_eq!(
            resolve_within(FILE.as_bytes(), Duration::ZERO).err(),
            Some(DegradedReason::Timeout)
        );
        assert!(resolve_within(FILE.as_bytes(), Duration::from_secs(60)).is_ok());
    }
}
