//! Tests of the Protocol Buffers import join.

use super::*;

fn file(path: &str, exports: &[(&str, u32)]) -> Arc<DeclaringFile> {
    Arc::new(DeclaringFile {
        path: path.to_string(),
        exports: exports
            .iter()
            .map(|(name, name_start)| ExportEdge {
                name: (*name).to_string(),
                name_start: *name_start,
            })
            .collect(),
    })
}

fn unbound(scope: &str, written: &str, start: u32) -> UnboundRef {
    UnboundRef {
        path: vec![scope.to_string(), written.to_string()],
        start,
        end: start + 1,
    }
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

#[test]
fn a_relative_name_binds_through_the_package_prefixes() {
    let visible = [file("common.proto", &[("acme.Money", 9)])];
    let edges = bind(&[unbound("acme.v1.Invoice", "Money", 40)], &visible);
    assert_eq!(edges, [edge(40, "common.proto", 9)]);
}

#[test]
fn the_innermost_scope_wins_over_an_outer_one() {
    let visible = [
        file("outer.proto", &[("acme.Money", 1)]),
        file("inner.proto", &[("acme.v1.Money", 2)]),
    ];
    let edges = bind(&[unbound("acme.v1.Invoice", "Money", 40)], &visible);
    assert_eq!(edges, [edge(40, "inner.proto", 2)]);
}

#[test]
fn a_leading_dot_names_the_symbol_absolutely() {
    let visible = [file("a.proto", &[("acme.v1.Money", 1), ("Money", 5)])];
    let edges = bind(&[unbound("acme.v1.Invoice", ".Money", 40)], &visible);
    assert_eq!(edges, [edge(40, "a.proto", 5)]);
}

#[test]
fn a_dotted_name_binds_to_a_nested_declaration() {
    let visible = [file("money.proto", &[("common.Money", 1), ("common.Money.Unit", 30)])];
    let edges = bind(&[unbound("acme.Invoice", "common.Money.Unit", 80)], &visible);
    assert_eq!(edges, [edge(80, "money.proto", 30)]);
}

#[test]
fn a_name_declared_in_two_visible_files_binds_to_both_and_an_undeclared_one_to_none() {
    let visible = [file("a.proto", &[("p.X", 1)]), file("b.proto", &[("p.X", 2)])];
    let edges = bind(&[unbound("p.M", "X", 10), unbound("p.M", "Gone", 20)], &visible);
    assert_eq!(edges, [edge(10, "a.proto", 1), edge(10, "b.proto", 2)]);
}

#[test]
fn a_malformed_reference_path_binds_nothing() {
    let visible = [file("a.proto", &[("X", 1)])];
    let reference = UnboundRef {
        path: vec!["X".to_string()],
        start: 3,
        end: 4,
    };
    assert_eq!(bind(&[reference], &visible), []);
}

#[test]
fn only_an_import_public_statement_is_public() {
    let import = |raw: &str| Import {
        module: Some("a.proto".to_string()),
        raw: raw.to_string(),
        start_byte: 0,
        end_byte: 0,
    };
    assert!(is_public(&import("import public \"a.proto\";")));
    assert!(!is_public(&import("import \"a.proto\";")));
    assert!(!is_public(&import("import weak \"a.proto\";")));
}

mod scan {
    use crate::config::ConfigV1;
    use crate::index::view::IndexView;
    use crate::path::RelPath;
    use crate::scanner::{EmbedMode, ScanSource, scan};
    use crate::store::{Store, VIEW_WORKING};

    const MONEY: &str = include_str!("../../../../tests/fixtures/intel/proto/common/money.proto");
    const RECEIPT: &str = include_str!("../../../../tests/fixtures/intel/proto/acme/v1/receipt.proto");
    const WRAPPER: &str = include_str!("../../../../tests/fixtures/intel/proto/acme/v1/wrapper.proto");
    const INVOICE: &str = include_str!("../../../../tests/fixtures/intel/proto/acme/v1/invoice.proto");
    const STRAY: &str = include_str!("../../../../tests/fixtures/intel/proto/other/stray.proto");

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn scan_repo(root: &std::path::Path, store: &mut Store) {
        let mut config = ConfigV1::with_defaults();
        config.code_intel.precise_resolution = true;
        scan(
            root,
            store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("scan");
    }

    fn offset(text: &str, anchor: &str, needle: &str) -> u32 {
        let at = text.find(anchor).expect("anchor");
        (at + anchor.find(needle).expect("needle")) as u32
    }

    fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
        let db = store.index_db.clone().expect("index");
        db.view()
            .definition_of(&RelPath::from(use_rel), use_start)
            .map(|(def, at)| (def.to_string(), at))
    }

    #[test]
    fn type_references_bind_across_files_through_imports_and_follow_a_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [
            ("common/money.proto", MONEY),
            ("acme/v1/receipt.proto", RECEIPT),
            ("acme/v1/wrapper.proto", WRAPPER),
            ("acme/v1/invoice.proto", INVOICE),
            ("other/stray.proto", STRAY),
        ] {
            write(root, rel, text);
        }
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan_repo(root, &mut store);

        let invoice = "acme/v1/invoice.proto";
        let money = Some((
            "common/money.proto".to_string(),
            offset(MONEY, "message Money", "Money"),
        ));
        for anchor in [
            "common.Money total",
            ".common.Money absolute",
            "common.Money> by_currency",
            "Pay(common.Money)",
        ] {
            assert_eq!(
                definition(&store, invoice, offset(INVOICE, anchor, "Money")),
                money,
                "{anchor}"
            );
        }
        assert_eq!(
            definition(&store, invoice, offset(INVOICE, "common.Money.Unit unit", "Unit")),
            Some(("common/money.proto".to_string(), offset(MONEY, "message Unit", "Unit")))
        );
        let receipt_use = offset(INVOICE, "returns (Receipt)", "Receipt");
        let receipt_def = Some((
            "acme/v1/receipt.proto".to_string(),
            offset(RECEIPT, "message Receipt", "Receipt"),
        ));
        assert_eq!(
            definition(&store, invoice, receipt_use),
            receipt_def,
            "through import public"
        );
        assert_eq!(
            definition(&store, invoice, offset(INVOICE, "Status status", "Status")),
            None,
            "an undeclared name binds nothing"
        );

        std::fs::remove_file(root.join("acme/v1/receipt.proto")).expect("remove receipt");
        scan_repo(root, &mut store);
        assert_eq!(definition(&store, invoice, receipt_use), None);

        write(root, "acme/v1/receipt.proto", RECEIPT);
        scan_repo(root, &mut store);
        assert_eq!(definition(&store, invoice, receipt_use), receipt_def);
    }
}
